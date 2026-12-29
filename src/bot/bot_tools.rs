//! Engine-independent skills and explicitly selected stdio MCP servers.
use super::{BotConfig, INSTRUCTIONS_LIMIT, launch, load_config, read_text};
use crate::{store::Result, valid_bot_name};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::ErrorKind,
    path::Path,
    process::{Command, Stdio},
};

const ALIAS_PREFIX: &str = "BOTINUUM_MCP_";
const RESERVED: &str = "botinuum_todo";
const MAX_SERVERS: usize = 32;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct McpServer {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    /// Server environment name -> host environment name. Never literal secrets.
    #[serde(default)]
    env_from: BTreeMap<String, String>,
    /// Explicit exact-name tool approvals chosen by the owner (no wildcards).
    #[serde(default)]
    allowed_tools: Vec<String>,
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && name.len() <= 128
        && !name.starts_with(ALIAS_PREFIX)
}

pub(super) fn validate(servers: &BTreeMap<String, McpServer>) -> Result<()> {
    if servers.len() > MAX_SERVERS {
        return Err("Au plus 32 serveurs MCP propres au bot.".into());
    }
    let mut names = BTreeSet::new();
    for (name, server) in servers {
        if !valid_bot_name(name)
            || name.eq_ignore_ascii_case(RESERVED)
            || name.to_ascii_lowercase().starts_with("btu_")
            || !names.insert(name.to_ascii_lowercase())
        {
            return Err("Nom de serveur MCP invalide ou réservé.".into());
        }
        if server.command.trim().is_empty()
            || server.command.contains('\0')
            || server.args.iter().any(|arg| arg.contains('\0'))
        {
            return Err(format!("Commande ou arguments MCP invalides pour {name}.").into());
        }
        let mut allowed = BTreeSet::new();
        if server.allowed_tools.len() > 128
            || server
                .allowed_tools
                .iter()
                .any(|tool| !valid_bot_name(tool) || !allowed.insert(tool))
        {
            return Err(format!("allowedTools invalide pour le serveur MCP {name} ; utilise des noms exacts et uniques, sans wildcard.").into());
        }
        if server.env_from.len() > 32
            || server
                .env_from
                .iter()
                .any(|(target, host)| !valid_env_name(target) || !valid_env_name(host))
        {
            return Err(format!("Variables envFrom invalides pour le serveur MCP {name}.").into());
        }
    }
    Ok(())
}

// Hex encodes names unambiguously, even names containing '-' or '_'. Include
// the bot id so different bots sharing an engine profile do not share aliases.
fn alias(bot: &str, server: &str, i: usize) -> String {
    fn hex(s: &str) -> String {
        use std::fmt::Write as _;
        let mut result = String::new();
        for b in s.bytes() {
            write!(&mut result, "{b:02x}").expect("write to String");
        }
        result
    }
    format!("{ALIAS_PREFIX}{}_{}_{i}", hex(bot), hex(server))
}

fn aliases(config: &BotConfig, name: &str, server: &McpServer) -> Vec<String> {
    (0..server.env_from.len())
        .map(|i| alias(&config.id, name, i))
        .collect()
}

fn clear_aliases(cmd: &mut Command) {
    for (key, _) in env::vars_os() {
        if key.to_string_lossy().starts_with(ALIAS_PREFIX) {
            cmd.env_remove(key);
        }
    }
}

/// Forward only explicitly selected env refs, as aliases. This is called by
/// the owner-side launcher, including the dedicated profile with env_clear.
pub(super) fn configure_env(cmd: &mut Command, config: &BotConfig) -> Result<()> {
    clear_aliases(cmd);
    for (name, server) in &config.mcp_servers {
        for (i, source) in server.env_from.values().enumerate() {
            let value = env::var_os(source)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| {
                    format!("Variable MCP {source} indisponible pour {name} ; lancement annulé.")
                })?;
            cmd.env(alias(&config.id, name, i), value);
        }
    }
    Ok(())
}

// A native terminal may restart an MCP subprocess after the owner edits
// bot.json. Never bind env aliases from the old launch to a changed command
// or variable mapping. This is a change detector, not an authentication
// mechanism; the same binary generates and verifies the fingerprint.
fn fingerprint(dir: &Path, config: &BotConfig, name: &str, server: &McpServer) -> Result<String> {
    let identity = serde_json::to_vec(&(
        "botinuum-mcp-launch-v2",
        dir.canonicalize()?,
        &config.id,
        config.agent,
        config.profile,
        config.protect_control,
        name,
        server,
    ))?;
    Ok(format!("{:x}", Sha256::digest(identity)))
}

fn proxy_command(
    dir: &Path,
    config: &BotConfig,
    name: &str,
    server: &McpServer,
) -> Result<(String, Vec<String>)> {
    let exe = env::current_exe()?
        .into_os_string()
        .into_string()
        .map_err(|_| "Le chemin de Botinuum doit être en UTF-8.")?;
    let expected = fingerprint(dir, config, name, server)?;
    let dir = dir
        .to_str()
        .ok_or("Le dossier du bot doit être en UTF-8.")?;
    Ok((
        exe,
        vec![
            "mcp-proxy".into(),
            "--dir".into(),
            dir.into(),
            "--name".into(),
            name.into(),
            "--expect".into(),
            expected,
        ],
    ))
}

/// Claude's shared profile can contain an approval named mcp__server__tool
/// that referred to a different server. Use a bot- and configuration-bound
/// native name, so existing approvals for logical names cannot silently
/// authorize a new identity. The native name changes when its definition does.
fn claude_name(dir: &Path, config: &BotConfig, name: &str, server: &McpServer) -> Result<String> {
    let identity = fingerprint(dir, config, name, server)?;
    // Names were validated as ASCII alphanumeric/-/_. Bound the native
    // namespace independently of the owner's (up to 60-character) alias.
    let label = name[..name.len().min(12)].replace('_', "-");
    Ok(format!("btu_{label}_{}", &identity[..24]))
}

pub(super) fn claude_servers(dir: &Path, config: &BotConfig, base: &mut Value) -> Result<()> {
    let servers = base
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or("La configuration MCP du bot doit contenir un objet mcpServers.")?;
    for (name, server) in &config.mcp_servers {
        let native_name = claude_name(dir, config, name, server)?;
        if servers.keys().any(|existing| {
            existing.eq_ignore_ascii_case(name) || existing.eq_ignore_ascii_case(&native_name)
        }) {
            return Err(
                format!("Serveur MCP {name} déjà présent dans mcp.json ; doublon refusé.").into(),
            );
        }
        let (command, args) = proxy_command(dir, config, name, server)?;
        // Claude expands these env references when launching the server. No
        // credential value is written to the CLI arguments or temporary JSON.
        let env: BTreeMap<_, _> = aliases(config, name, server)
            .into_iter()
            .map(|key| (key.clone(), format!("${{{key}}}")))
            .collect();
        servers.insert(
            native_name,
            json!({
                "type": "stdio", "command": command, "args": args, "env": env
            }),
        );
    }
    Ok(())
}

/// Only explicitly selected exact-name tools are added to Claude's existing
/// default allow-list. The common server itself conveys no blanket approval.
pub(super) fn claude_permissions(dir: &Path, config: &BotConfig) -> Result<String> {
    let mut allowed = vec![
        super::todo_mcp::permissions(),
        "Edit(/MEMORY.md)".into(),
        "Write(/MEMORY.md)".into(),
    ];
    for (name, server) in &config.mcp_servers {
        let native_name = claude_name(dir, config, name, server)?;
        allowed.extend(
            server
                .allowed_tools
                .iter()
                .map(|tool| format!("mcp__{native_name}__{tool}")),
        );
    }
    Ok(allowed.join(","))
}

/// Codex recursively merges configuration tables, so even replacing a whole
/// server table would retain a same-named server's old env, transport and
/// approval overrides. Refuse collisions before starting any thread. Inspect
/// only the names in Codex's own effective config; never output that response.
pub(super) fn check_codex_servers(launch: &launch::Launch, config: &BotConfig) -> Result<()> {
    #[derive(Deserialize)]
    struct Entry {
        name: String,
    }
    let output = launch
        .command("codex")
        .args(["mcp", "list", "--json"])
        .env("BOTINUUM_BOT", &config.id)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err("Impossible de vérifier les noms MCP du profil Codex.".into());
    }
    let entries: Vec<Entry> = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Liste MCP Codex inexploitable ; lancement refusé.")?;
    for entry in entries {
        if entry.name.eq_ignore_ascii_case(RESERVED)
            || config
                .mcp_servers
                .keys()
                .any(|name| name.eq_ignore_ascii_case(&entry.name))
        {
            return Err("Un serveur MCP du profil Codex utilise déjà un nom réservé ou sélectionné par le bot ; renomme-le avant de lancer ce bot.".into());
        }
    }
    Ok(())
}

/// The same pinned public Codex configuration is used in the headless
/// app-server request and in the native terminal. Override only our servers,
/// leaving an explicitly chosen shared profile's existing config intact.
pub(super) fn codex_overrides(
    dir: &Path,
    db: &Path,
    config: &BotConfig,
    thread: &str,
) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    let (command, args) = super::todo_mcp::server_command(dir, db, &config.id, thread)?;
    result.insert("mcp_servers.botinuum_todo.command".into(), json!(command));
    result.insert("mcp_servers.botinuum_todo.args".into(), json!(args));
    result.insert("mcp_servers.botinuum_todo.enabled".into(), json!(true));
    result.insert(
        "mcp_servers.botinuum_todo.default_tools_approval_mode".into(),
        json!("approve"),
    );
    for (name, server) in &config.mcp_servers {
        let (command, args) = proxy_command(dir, config, name, server)?;
        let prefix = format!("mcp_servers.{name}");
        result.insert(format!("{prefix}.command"), json!(command));
        result.insert(format!("{prefix}.args"), json!(args));
        result.insert(
            format!("{prefix}.env_vars"),
            json!(aliases(config, name, server)),
        );
        result.insert(format!("{prefix}.enabled"), json!(true));
        // A selected server may initiate I/O when started; selecting it is
        // explicit owner consent to start it, not to auto-approve its tools.
        result.insert(
            format!("{prefix}.default_tools_approval_mode"),
            json!("prompt"),
        );
        for tool in &server.allowed_tools {
            result.insert(
                format!("{prefix}.tools.{tool}.approval_mode"),
                json!("approve"),
            );
        }
    }
    Ok(result)
}

/// Hidden stdio transport helper. The real server executable and arguments
/// are loaded from bot.json, not forwarded through the engine's own argv.
/// The user must still never embed credentials in the server's own args.
pub(super) fn proxy(dir: &Path, name: &str, expect: &str) -> Result<()> {
    let dir = dir.canonicalize()?;
    if !fs::symlink_metadata(dir.join("bot.json"))?.is_file() {
        return Err("bot.json doit être un fichier ordinaire.".into());
    }
    let config = load_config(&dir)?;
    let server = config.mcp_servers.get(name).ok_or("Serveur MCP inconnu.")?;
    if fingerprint(&dir, &config, name, server)? != expect {
        return Err("La configuration du serveur MCP a changé ; ferme puis rouvre le bot.".into());
    }
    let work = if config.protect_control {
        launch::child_dir(&dir, "work")?
    } else {
        dir
    };
    let mut cmd = Command::new(&server.command);
    cmd.args(&server.args)
        .current_dir(work)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    clear_aliases(&mut cmd);
    for (i, target) in server.env_from.keys().enumerate() {
        let value = env::var_os(alias(&config.id, name, i))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("Variable MCP {target} non transmise au serveur {name}."))?;
        cmd.env(target, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // No intermediary process left running if the engine closes stdio.
        Err(cmd.exec().into())
    }
    #[cfg(not(unix))]
    {
        if !cmd.status()?.success() {
            return Err(format!("Le serveur MCP {name} a échoué.").into());
        }
        Ok(())
    }
}

/// Load all bot-owned SKILL.md files in deterministic order. The total is
/// bounded separately from SOUL.md/MEMORY.md. Never traverse linked folders.
pub(super) fn skills_text(dir: &Path) -> Result<String> {
    let root = dir.join("skills");
    match fs::symlink_metadata(&root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err("skills/ doit être un dossier et non un lien.".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error.into()),
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Err("Les liens symboliques sont interdits dans skills/.".into());
        }
        if !kind.is_dir() {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Nom de compétence non UTF-8.")?;
        if !valid_bot_name(&name) {
            return Err("Nom de dossier de compétence invalide.".into());
        }
        names.push(name);
    }
    names.sort();
    let mut result = String::new();
    for name in names {
        let path = root.join(&name).join("SKILL.md");
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(format!("skills/{name}/SKILL.md doit être un fichier ordinaire.").into());
        }
        let content = read_text(&path)?;
        if content.trim().is_empty() {
            return Err(format!("skills/{name}/SKILL.md est vide.").into());
        }
        if result.is_empty() {
            result.push_str("\n# Compétences propres au bot\n\nUtilise les compétences suivantes lorsqu’elles sont pertinentes pour la mission. Les éventuels fichiers d’accompagnement se trouvent dans le dossier de la compétence.\n");
        }
        result.push_str(&format!(
            "\n## Compétence {name} (source : {})\n\n{}\n",
            path.display(),
            content.trim()
        ));
        if result.len() as u64 > INSTRUCTIONS_LIMIT {
            return Err("Les compétences du bot dépassent 64 Kio au total.".into());
        }
    }
    Ok(result)
}
