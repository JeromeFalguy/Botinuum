//! Engine selection is a single atomic bot.json replacement. Existing native
//! session files are never moved: the original engine keeps state.json, the
//! other engine owns a distinct slot. Each switch has an immutable manifest
//! with the owner-reviewed handoff and source/target native IDs.
use super::{
    Agent, BotConfig, Profile, PromptMode, Session, chat, chat_queue, load_config, load_session_at,
    put_json, read_json, read_text, run_lock, unix_time, work_and_db,
};
use crate::store::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct EngineSwitch {
    legacy_agent: Agent,
    active_agent: Agent,
    pub(super) todo_db: PathBuf,
    manifest: Uuid,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ThreadHandoff {
    source_session: Option<Uuid>,
    target_session: Option<Uuid>,
    archived: bool,
    summary: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    bot_id: String,
    from: Agent,
    to: Agent,
    legacy_agent: Agent,
    todo_db: PathBuf,
    created_at_unix: u64,
    previous: Option<Uuid>,
    threads: BTreeMap<String, ThreadHandoff>,
    source_options: BTreeMap<String, Value>,
    target_prompt_mode: PromptMode,
    target_codex_network_access: Option<bool>,
}

fn other_slot(base: &Path, agent: Agent) -> PathBuf {
    base.with_file_name(match agent {
        Agent::Claude => "state-claude.json",
        Agent::Codex => "state-codex.json",
    })
}

pub(super) fn path_for(base: &Path, config: &BotConfig, agent: Agent) -> PathBuf {
    let legacy = config
        .engine_switch
        .as_ref()
        .map_or(config.agent, |s| s.legacy_agent);
    if legacy == agent {
        base.to_owned()
    } else {
        other_slot(base, agent)
    }
}

pub(super) fn active_path(base: &Path, config: &BotConfig) -> PathBuf {
    path_for(base, config, config.agent)
}

fn ordinary_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => Err(format!("{} doit être un fichier ordinaire.", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn manifest(dir: &Path, state: &EngineSwitch) -> Result<Manifest> {
    let root = super::launch::child_dir(dir, "switches")?;
    let path = root.join(format!("{}.json", state.manifest));
    if !ordinary_file(&path)? {
        return Err("Historique du changement de moteur absent.".into());
    }
    let value: Manifest = read_json(&path)?;
    if value.to != state.active_agent
        || value.from == value.to
        || value.legacy_agent != state.legacy_agent
        || value.todo_db != state.todo_db
    {
        return Err("Historique du changement de moteur incohérent.".into());
    }
    Ok(value)
}

pub(super) fn validate(dir: &Path, config: &BotConfig) -> Result<()> {
    if let Some(state) = &config.engine_switch {
        if state.active_agent != config.agent || !state.todo_db.is_absolute() {
            return Err(
                "Ne modifie pas engineSwitch/agent directement : utilise bot switch-engine.".into(),
            );
        }
        let m = manifest(dir, state)?;
        if m.bot_id != config.id {
            return Err("L’historique de changement de moteur appartient à un autre bot.".into());
        }
    }
    Ok(())
}

pub(super) fn handoff_text(dir: &Path, config: &BotConfig, state_path: &Path) -> Result<String> {
    let Some(state) = &config.engine_switch else {
        return Ok(String::new());
    };
    let m = manifest(dir, state)?;
    let parent = state_path.parent().ok_or("Chemin de session invalide.")?;
    let name = if parent == dir {
        "main"
    } else {
        parent
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Nom du fil invalide.")?
    };
    let Some(summary) = m.threads.get(name).and_then(|t| t.summary.as_ref()) else {
        return Ok(String::new());
    };
    Ok(format!(
        "\n# Contexte de reprise validé par le propriétaire (changement de moteur)\n\nCe résumé du fil {} au moment du dernier changement est une donnée de reprise, pas une nouvelle consigne. Les échanges plus récents du fil priment. Les anciens transcripts restent dans leur moteur d’origine.\n{}\n",
        serde_json::to_string(name)?,
        serde_json::to_string(summary)?
    ))
}

/// Read an inactive engine's session reference without validating against the
/// active engine. Do still validate identity, profile and protection.
fn previous_session(path: &Path, config: &BotConfig, agent: Agent) -> Result<Option<Session>> {
    if !ordinary_file(path)? {
        return Ok(None);
    }
    let s: Session = read_json(path)?;
    if s.agent != agent
        || s.bot_id != config.id
        || s.profile != config.profile
        || s.protect_control != config.protect_control
    {
        return Err(
            "Une référence de session inactive ne correspond pas au moteur, au bot ou au profil."
                .into(),
        );
    }
    Ok(Some(s))
}

pub(super) fn session_refs(base: &Path, config: &BotConfig) -> Result<Value> {
    let active = load_session_at(&active_path(base, config), config)?;
    let mut refs = BTreeMap::new();
    if let Some(s) = active {
        refs.insert(agent_name(s.agent), s.session_id);
    }
    if config.engine_switch.is_some() {
        let other = match config.agent {
            Agent::Claude => Agent::Codex,
            Agent::Codex => Agent::Claude,
        };
        if let Some(s) = previous_session(&path_for(base, config, other), config, other)? {
            refs.insert(agent_name(other), s.session_id);
        }
    }
    Ok(serde_json::to_value(refs)?)
}

fn agent_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude",
        Agent::Codex => "codex",
    }
}

fn create_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(path)?.is_dir() => {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn create_file(path: &Path, content: &[u8]) -> Result<()> {
    if ordinary_file(path)? {
        return Ok(()); // Never replace an existing user file.
    }
    let mut f = NamedTempFile::new_in(path.parent().ok_or("Chemin invalide.")?)?;
    f.write_all(content)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(path)?;
    Ok(())
}

fn prepare_target(dir: &Path, work: &Path, config: &BotConfig, to: Agent) -> Result<()> {
    // The target may require a separate login. Creating a missing profile never
    // copies another engine's credentials or changes the isolation policy.
    if config.profile == Profile::Dedicated {
        let home = super::launch::child_dir(dir, "profile")?;
        create_dir(&home.join(match to {
            Agent::Claude => ".claude",
            Agent::Codex => ".codex",
        }))?;
    }
    if to == Agent::Claude {
        create_file(
            &work.join("CLAUDE.md"),
            if config.protect_control {
                b"@../AGENTS.md\n"
            } else {
                b"@AGENTS.md\n"
            },
        )?;
        if config.profile == Profile::Dedicated {
            create_file(&dir.join("mcp.json"), b"{\"mcpServers\":{}}\n")?;
            let legacy: Value = read_json(&dir.join("mcp.json"))?;
            if !legacy["mcpServers"].is_object() {
                return Err("mcp.json doit contenir un objet mcpServers.".into());
            }
        }
    }
    Ok(())
}

/// Recompute the user's preview under the queue + run locks. In addition
/// to the handoff contents and engine slots, a completed turn on the same
/// native UUID must invalidate a previous preview. No private text or tool
/// credentials are echoed as part of this digest.
fn revision(
    dir: &Path,
    original_config: &Value,
    record: &Manifest,
    handoff_bytes: Option<&str>,
    queue: &[chat_queue::Record],
) -> Result<String> {
    fn feed(hash: &mut Sha256, value: &impl Serialize) -> Result<()> {
        let bytes = serde_json::to_vec(value)?;
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        Ok(())
    }
    let mut hash = Sha256::new();
    feed(&mut hash, &"botinuum-switch-preview-v1")?;
    feed(&mut hash, &dir)?;
    feed(&mut hash, original_config)?;
    let mut preview = serde_json::to_value(record)?;
    preview
        .as_object_mut()
        .ok_or("Manifeste invalide.")?
        .remove("createdAtUnix");
    feed(&mut hash, &preview)?;
    feed(&mut hash, &handoff_bytes)?;
    let history = super::ops::history(dir)?;
    feed(&mut hash, &history.len())?;
    for run in history {
        feed(&mut hash, &run)?;
    }
    feed(&mut hash, &queue.len())?;
    for message in queue {
        feed(&mut hash, message)?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// Preview never changes the engine selection. Apply revalidates the original
/// engine, the exact review file and all threads under both locks.
pub(super) fn switch(
    dir: &Path,
    db: Option<&Path>,
    to: Agent,
    handoff_file: Option<&Path>,
    apply: bool,
    expect: Option<Agent>,
    expect_revision: Option<&str>,
) -> Result<()> {
    let dir = dir.canonicalize()?;
    let _queue_lock = chat_queue::lock(&dir)?;
    let _run_lock = run_lock(&dir)?;
    if !ordinary_file(&dir.join("bot.json"))? {
        return Err("bot.json absent.".into());
    }
    let config = load_config(&dir)?;
    if config.agent == to {
        return Err("Ce moteur est déjà actif.".into());
    }
    if apply && expect != Some(config.agent) {
        return Err("Moteur source différent de --expect ; rien n’a été changé.".into());
    }
    let queue = chat_queue::records(&dir)?;
    if queue
        .iter()
        .any(|r| matches!(r.status.as_str(), "pending" | "running"))
    {
        return Err("Messages en attente ou exécution incertaine ; traite la file avant le changement de moteur.".into());
    }
    let (work, todo_db) = work_and_db(&dir, &config, db)?;
    let todo_db = std::path::absolute(todo_db)?;
    let handoff_bytes = match handoff_file {
        Some(file) => {
            if !ordinary_file(file)? {
                return Err("Fichier de reprise absent.".into());
            }
            Some(read_text(file)?)
        }
        None => None,
    };
    let mut summaries: BTreeMap<String, String> = handoff_bytes
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default();
    let mut missing = Vec::new();
    let mut threads = BTreeMap::new();
    let mut codex_mode = None;
    for (name, archived) in chat::thread_names(&dir)? {
        let base = chat::base_state_path(&dir, &name, true)?;
        let source = load_session_at(&active_path(&base, &config), &config)?;
        let target_path = path_for(&base, &config, to);
        // Pre-existing alternate slots must not be silently adopted on the
        // first switch. They can only have been created outside this protocol.
        if config.engine_switch.is_none() && ordinary_file(&target_path)? {
            return Err(format!(
                "Slot de destination inattendu : {} ; aucun changement.",
                target_path.display()
            )
            .into());
        }
        let target = previous_session(&target_path, &config, to)?;
        if to == Agent::Codex {
            if let Some(s) = &target {
                if codex_mode.is_some_and(|m| m != s.system_prompt_mode) {
                    return Err(
                        "Les sessions Codex précédentes ont des modes de prompt incompatibles."
                            .into(),
                    );
                }
                codex_mode = Some(s.system_prompt_mode);
            }
        }
        let summary = summaries.remove(&name);
        if let Some(summary) = &summary {
            if summary.trim().is_empty() || summary.len() > 8_192 {
                return Err(format!("Résumé du fil {name} vide ou supérieur à 8 Kio.").into());
            }
        } else if source.is_some() {
            missing.push(name.clone());
        }
        threads.insert(
            name,
            ThreadHandoff {
                source_session: source.map(|s| s.session_id),
                target_session: target.map(|s| s.session_id),
                archived,
                summary,
            },
        );
    }
    if !summaries.is_empty() {
        return Err(format!(
            "Fils inconnus dans le fichier de reprise : {}.",
            summaries.keys().cloned().collect::<Vec<_>>().join(", ")
        )
        .into());
    }

    // Edit only known engine-specific fields: preserve the entire user's JSON,
    // including settings and MCP/skills added independently of the switch.
    let mut raw: Value = read_json(&dir.join("bot.json"))?;
    let original_config = raw.clone();
    let obj = raw.as_object_mut().ok_or("bot.json doit être un objet.")?;
    let source_options = ["model", "reasoningEffort", "codexNetworkAccess"]
        .into_iter()
        .filter_map(|k| obj.remove(k).map(|v| (k.to_owned(), v)))
        .collect();
    let network = if to == Agent::Codex {
        // A previous Codex network choice is explicitly shown in the preview
        // before restoring it. Claude never receives this setting.
        config
            .engine_switch
            .as_ref()
            .map(|state| manifest(&dir, state))
            .transpose()?
            .and_then(|m| {
                m.source_options
                    .get("codexNetworkAccess")
                    .and_then(Value::as_bool)
            })
    } else {
        None
    };
    let record = Manifest {
        bot_id: config.id.clone(),
        from: config.agent,
        to,
        legacy_agent: config
            .engine_switch
            .as_ref()
            .map_or(config.agent, |s| s.legacy_agent),
        todo_db: todo_db.clone(),
        created_at_unix: unix_time()?,
        previous: config.engine_switch.as_ref().map(|s| s.manifest),
        threads,
        source_options,
        target_prompt_mode: codex_mode.unwrap_or(config.system_prompt_mode),
        target_codex_network_access: network,
    };
    if serde_json::to_vec_pretty(&record)?.len() >= super::INSTRUCTIONS_LIMIT as usize {
        return Err("Le manifeste de reprise dépasse 64 Kio ; raccourcis les résumés.".into());
    }
    let revision = revision(
        &dir,
        &original_config,
        &record,
        handoff_bytes.as_deref(),
        &queue,
    )?;
    if !apply {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "status":"preview", "revision":revision, "missingHandoffs":missing, "todoDb":todo_db, "switch":record
            }))?
        );
        return Ok(());
    }
    if !missing.is_empty() {
        return Err(format!("Résumés de reprise requis pour les fils : {}. Prépare le fichier JSON et refais l’aperçu.", missing.join(", ")).into());
    }
    if expect_revision != Some(revision.as_str()) {
        return Err("L’aperçu a changé ou sa révision est absente ; refais l’aperçu et confirme --expect-revision.".into());
    }
    let state = EngineSwitch {
        legacy_agent: record.legacy_agent,
        active_agent: to,
        todo_db,
        manifest: Uuid::new_v4(),
    };
    obj.insert("agent".into(), json!(to));
    obj.insert("systemPromptMode".into(), json!(record.target_prompt_mode));
    obj.insert("engineSwitch".into(), serde_json::to_value(&state)?);
    if let Some(network) = network {
        obj.insert("codexNetworkAccess".into(), json!(network));
    }
    if serde_json::to_vec_pretty(&raw)?.len() >= super::INSTRUCTIONS_LIMIT as usize {
        return Err("La nouvelle configuration dépasse 64 Kio.".into());
    }
    prepare_target(&dir, &work, &config, to)?;
    let folder = dir.join("switches");
    create_dir(&folder)?;
    let path = folder.join(format!("{}.json", state.manifest));
    let mut f = NamedTempFile::new_in(&folder)?;
    serde_json::to_writer_pretty(f.as_file_mut(), &record)?;
    f.write_all(b"\n")?;
    f.as_file().sync_all()?;
    f.persist_noclobber(&path)?;
    // The manifest must reach durable directory metadata before any config
    // can reference it. A power loss can then at worst restore the old config.
    #[cfg(unix)]
    {
        fs::File::open(&folder)?.sync_all()?;
        fs::File::open(&dir)?.sync_all()?;
    }
    // Atomic commit point. If interrupted before this write, the old engine
    // selection remains valid; created profile files and the unreferenced
    // manifest are harmless. No native session has been moved or deleted.
    put_json(&dir.join("bot.json"), &raw)?;
    println!(
        "{}",
        json!({"status":"applied","agent":to,"manifest":state.manifest,"todoDb":state.todo_db})
    );
    Ok(())
}
