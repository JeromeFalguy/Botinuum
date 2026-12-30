//! Drafts are untrusted data from a bot. Only the owner's CLI, after an
//! exact preview, may publish a new trigger in the control configuration.
use super::{
    BotConfig, INSTRUCTIONS_LIMIT, chat_queue, launch, load_config, ops, put_json, run_lock,
};
use crate::store::Result;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const FOLDER: &str = "automation-proposals";

#[derive(Subcommand)]
pub enum ProposalCommand {
    /// Lister les brouillons d'automatisation proposés par le bot.
    List {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Voir le brouillon exact et sa révision ; ne modifie aucun fichier.
    Preview {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
    },
    /// Enregistrer un nouveau déclencheur après validation de l'aperçu.
    Apply {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
        #[arg(long)]
        expect: String,
    },
    /// Rejeter un brouillon après validation de son aperçu.
    Reject {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
        #[arg(long)]
        expect: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    name: String,
    trigger: ops::Trigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_thread: Option<String>,
}

fn drafts_dir(dir: &Path, config: &BotConfig, create: bool) -> Result<Option<PathBuf>> {
    let work = if config.protect_control {
        launch::child_dir(dir, "work")?
    } else {
        dir.to_owned()
    };
    let folder = work.join(FOLDER);
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&folder) {
            Ok(()) => super::sync_dir(&work)?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    match fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() => {
            if folder.canonicalize()? != folder {
                return Err(
                    "Le dossier des propositions ne doit pas contenir de lien symbolique.".into(),
                );
            }
            Ok(Some(folder))
        }
        Ok(_) => Err("Le dossier des propositions doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound && !create => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn open_regular(path: &Path) -> Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("Le fichier de proposition/configuration doit être ordinaire.".into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Refuse a symlink substitution and avoid blocking on a substituted FIFO.
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err("Le fichier de proposition/configuration doit être ordinaire.".into());
    }
    Ok(file)
}

fn read_exact(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(INSTRUCTIONS_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > INSTRUCTIONS_LIMIT {
        return Err("Le fichier de proposition/configuration dépasse 64 Kio.".into());
    }
    Ok(bytes)
}

fn validate_new(dir: &Path, config: &BotConfig, draft: &Draft) -> Result<()> {
    // Never let an invisible control or bidi override disguise a command
    // in the actual human preview. JSON shows newlines/tab/CR as escapes.
    fn visible(value: &Value) -> bool {
        match value {
            Value::String(s) => s
                .chars()
                .all(|c| matches!(c, '\n' | '\r' | '\t') || !crate::unsafe_char(c)),
            Value::Array(values) => values.iter().all(visible),
            Value::Object(map) => map.values().all(visible),
            _ => true,
        }
    }
    if !visible(&serde_json::to_value(draft)?) {
        return Err("Caractères de contrôle invisibles interdits dans une proposition.".into());
    }
    ops::validate_trigger(dir, &draft.name, &draft.trigger)?;
    if draft.trigger.kind == ops::TriggerKind::Schedule && draft.trigger.schedule.is_none() {
        return Err("Une proposition de planning doit préciser son expression cron UTC.".into());
    }
    if config.triggers.contains_key(&draft.name) {
        return Err(format!(
            "Le déclencheur {} existe déjà ; une proposition ne peut pas le remplacer.",
            draft.name
        )
        .into());
    }
    Ok(())
}

pub(super) fn schema() -> Value {
    // The Rust Trigger deserializer and validator are authoritative. In
    // particular, inspecting a command here never executes it.
    json!({
        "name": {"type":"string","maxLength":60,"description":"Nom inédit, caractères alphanumériques, - ou _."},
        "trigger": {
            "type":"object",
            "description":"Règle proposée. Un planning intégré utilise une expression cron à cinq champs en UTC.",
            "properties":{
                "type":{"type":"string","enum":["schedule","event"]},
                "prompt":{"type":"string"},
                "schedule":{
                    "type":"object",
                    "properties":{"cron":{"type":"string"},"timezone":{"type":"string","enum":["UTC"]}},
                    "required":["cron"],"additionalProperties":false
                },
                "paused":{"type":"boolean"},
                "preCheck":{
                    "type":"object",
                    "description":"fileExists (path relatif), todoOpen, ou command (command, args, timeoutSeconds). Aucune commande ne sera exécutée avant confirmation du propriétaire.",
                    "properties":{
                        "type":{"type":"string","enum":["fileExists","todoOpen","command"]},
                        "path":{"type":"string"},
                        "command":{"type":"string"},
                        "args":{"type":"array","items":{"type":"string"}},
                        "timeoutSeconds":{"type":"integer","minimum":1}
                    },
                    "required":["type"],"additionalProperties":false
                },
                "thread":{
                    "type":"object",
                    "properties":{"type":{"type":"string","enum":["main","existing","new"]},"name":{"type":"string"}},
                    "required":["type"],"additionalProperties":false
                },
                "destination":{
                    "type":"object",
                    "description":"thread (nom du fil destinataire), external (commande et arguments explicitement approuvés par le propriétaire), notification.",
                    "properties":{
                        "type":{"type":"string","enum":["thread","external","notification"]},
                        "thread":{"type":"string"},
                        "command":{"type":"string"},
                        "args":{"type":"array","items":{"type":"string"}},
                        "timeoutSeconds":{"type":"integer","minimum":1}
                    },
                    "required":["type"],"additionalProperties":false
                }
            },
            "required":["type","prompt"],"additionalProperties":false
        }
    })
}

/// The native MCP server receives the canonical directory from the launcher,
/// never from a tool call. It may create only a draft in the writable workdir.
pub(super) fn propose(dir: &Path, bot: &str, thread: Option<&str>, args: &Value) -> Result<Value> {
    let dir = dir.canonicalize()?;
    let config = load_config(&dir)?;
    if config.id != bot {
        return Err("Le bot de la proposition ne correspond pas au lanceur.".into());
    }
    let mut draft: Draft = serde_json::from_value(args.clone())?;
    if draft.source_thread.is_some() {
        return Err("Le fil source est fixé par le lanceur.".into());
    }
    if let Some(thread) = thread {
        super::chat::state_path(&dir, &config, thread, false)?;
        draft.source_thread = Some(thread.into());
    }
    validate_new(&dir, &config, &draft)?;
    if serde_json::to_vec_pretty(&draft)?.len() as u64 >= INSTRUCTIONS_LIMIT {
        return Err("La proposition dépasse 64 Kio.".into());
    }
    let folder = drafts_dir(&dir, &config, true)?.ok_or("Dossier des propositions absent.")?;
    let id = Uuid::new_v4();
    // persist_noclobber uses a private temporary file within the same
    // directory, with no partial publication or existing file replacement.
    use std::io::Write;
    let mut temp = tempfile::NamedTempFile::new_in(&folder)?;
    serde_json::to_writer_pretty(temp.as_file_mut(), &draft)?;
    temp.write_all(b"\n")?;
    temp.as_file_mut().sync_all()?;
    temp.persist_noclobber(folder.join(format!("{id}.json")))?;
    super::sync_dir(&folder)?;
    Ok(json!({
        "id":id,
        "status":"pending_confirmation",
        "name":draft.name,
        "source_thread":draft.source_thread,
        "trigger":draft.trigger,
        "message":"Présente cette proposition à l'utilisateur. Elle n'est ni enregistrée dans bot.json ni lancée. Le propriétaire doit prévisualiser puis confirmer depuis la CLI."
    }))
}

struct Preview {
    draft: Draft,
    revision: String,
    raw_config: Value,
    draft_path: PathBuf,
}

fn preview(dir: &Path, config: &BotConfig, id: Uuid) -> Result<Preview> {
    let folder = drafts_dir(dir, config, false)?.ok_or("Dossier des propositions absent.")?;
    let draft_path = folder.join(format!("{id}.json"));
    let bytes = read_exact(&draft_path)?;
    let draft: Draft = serde_json::from_slice(&bytes)?;
    validate_new(dir, config, &draft)?;
    let config_bytes = read_exact(&dir.join("bot.json"))?;
    let raw_config: Value = serde_json::from_slice(&config_bytes)?;
    let hash_input = serde_json::to_vec(&(
        "botinuum-automation-proposal-v1",
        dir,
        id,
        &config_bytes,
        &bytes,
    ))?;
    let revision = format!("{:x}", Sha256::digest(hash_input));
    Ok(Preview {
        draft,
        revision,
        raw_config,
        draft_path,
    })
}

pub(super) fn pending(dir: &Path, config: &BotConfig) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    if let Some(folder) = drafts_dir(dir, config, false)? {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let Some(id) = entry
                .path()
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            if entry.path().extension().is_none_or(|s| s != "json") {
                continue;
            }
            match preview(dir, config, id) {
                Ok(p) => {
                    rows.push(json!({"id":id,"name":p.draft.name,"source_thread":p.draft.source_thread,"status":"pending_confirmation"}))
                }
                Err(_) => rows.push(json!({"id":id,"status":"invalid_or_already_registered"})),
            }
        }
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(rows)
}

pub(super) fn execute(command: ProposalCommand, db: Option<&Path>) -> Result<()> {
    execute_to(command, db, &mut std::io::stdout())
}

pub(super) fn execute_to(
    command: ProposalCommand,
    _db: Option<&Path>,
    out: &mut dyn Write,
) -> Result<()> {
    let dir = match &command {
        ProposalCommand::List { dir }
        | ProposalCommand::Preview { dir, .. }
        | ProposalCommand::Apply { dir, .. }
        | ProposalCommand::Reject { dir, .. } => dir.canonicalize()?,
    };
    // This is the owner CLI. We exclude active sessions and queue handoffs
    // during confirmation, and never invoke wake or the normal chat drain.
    let _queue = chat_queue::lock(&dir)?;
    let _run = run_lock(&dir)?;
    let config = load_config(&dir)?;
    match command {
        ProposalCommand::List { .. } => {
            let rows = pending(&dir, &config)?;
            writeln!(out, "{}", serde_json::to_string_pretty(&rows)?)?;
        }
        ProposalCommand::Preview { id, .. } => {
            let p = preview(&dir, &config, id)?;
            writeln!(
                out,
                "{}",
                serde_json::to_string_pretty(&json!({
                    "id":id,"status":"pending_confirmation","name":p.draft.name,"source_thread":p.draft.source_thread,"trigger":p.draft.trigger,
                    "revision":p.revision,
                    "warning":"Confirmer enregistre la règle, y compris les commandes éventuelles et leur exécution future. Ne confirme que si le déclencheur, le fil et la destination sont voulus."
                }))?
            )?;
        }
        ProposalCommand::Apply { id, expect, .. } => {
            let p = preview(&dir, &config, id)?;
            if p.revision != expect {
                return Err(
                    "La proposition ou bot.json a changé ; refais un aperçu avant de confirmer."
                        .into(),
                );
            }
            let mut raw = p.raw_config;
            let root = raw.as_object_mut().ok_or("bot.json invalide.")?;
            let triggers = root
                .entry("triggers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or("triggers invalide.")?;
            if triggers.contains_key(&p.draft.name) {
                return Err("Le déclencheur existe déjà ; aucune modification.".into());
            }
            triggers.insert(
                p.draft.name.clone(),
                serde_json::to_value(&p.draft.trigger)?,
            );
            if serde_json::to_vec_pretty(&raw)?.len() as u64 >= INSTRUCTIONS_LIMIT {
                return Err("La nouvelle configuration dépasserait 64 Kio.".into());
            }
            put_json(&dir.join("bot.json"), &raw)?;
            // Retain the original draft as audit data. Its revision is now
            // stale and its name is registered, so it cannot be applied twice.
            writeln!(
                out,
                "{}",
                json!({"id":id,"name":p.draft.name,"status":"registered"})
            )?;
        }
        ProposalCommand::Reject { id, expect, .. } => {
            let p = preview(&dir, &config, id)?;
            if p.revision != expect {
                return Err(
                    "La proposition ou bot.json a changé ; refais un aperçu avant de rejeter."
                        .into(),
                );
            }
            reject_draft(&p.draft_path)?;
            writeln!(out, "{}", json!({"id":id,"status":"rejected"}))?;
        }
    }
    Ok(())
}

// The draft directory is writable by the engine. Do not follow a symlink
// substituted between the owner preview and the unlink (Unix dirfd-relative
// removal only deletes a file inside the opened ordinary directory).
fn reject_draft(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::{
            ffi::CString,
            os::{
                fd::AsRawFd,
                unix::{ffi::OsStrExt, fs::OpenOptionsExt},
            },
        };
        let parent = path.parent().ok_or("Dossier de proposition absent.")?;
        let name = path.file_name().ok_or("Nom de proposition absent.")?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(parent)?;
        let name = CString::new(name.as_bytes())?;
        // SAFETY: name is NUL terminated, directory stays open for this call,
        // and flags=0 unlinks a non-directory entry relative to this FD.
        if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        directory.sync_all()?;
    }
    #[cfg(not(unix))]
    fs::remove_file(path)?;
    Ok(())
}
