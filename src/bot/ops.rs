use super::{BotConfig, Run, Session, load_config, load_session, read_json};
use crate::store::Result;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Trigger {
    #[serde(rename = "type")]
    pub kind: TriggerKind,
    pub prompt: String,
    pub pre_check: Option<PreCheck>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum TriggerKind {
    Schedule,
    Event,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields, rename_all = "camelCase")]
pub(super) enum PreCheck {
    FileExists { path: PathBuf },
    TodoOpen,
}

impl PreCheck {
    pub fn allows(&self, dir: &Path, db: &Path, bot_id: &str) -> Result<bool> {
        match self {
            Self::FileExists { path } => {
                if path.as_os_str().is_empty()
                    || !path.components().all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err(
                        "Le pré-check attend un chemin relatif dans le dossier du bot.".into(),
                    );
                }
                // Refuse symlinks in every component and only inspect metadata.
                let mut target = dir.to_path_buf();
                for component in path.components() {
                    target.push(component);
                    match fs::symlink_metadata(&target) {
                        Ok(m) if m.is_symlink() => {
                            return Err("Un lien symbolique est interdit dans ce pré-check.".into());
                        }
                        Ok(m) if target == dir.join(path) => return Ok(m.is_file()),
                        Ok(_) => {}
                        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(false)
            }
            Self::TodoOpen => {
                if !db.try_exists()? {
                    return Ok(false);
                }
                let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                conn.busy_timeout(std::time::Duration::from_secs(3))?;
                let exists = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM items WHERE bot=?1 AND state='todo')",
                    [bot_id],
                    |r| r.get(0),
                )?;
                Ok(exists)
            }
        }
    }
}

pub(super) fn history(dir: &Path) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(dir.join("runs"))? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|ext| ext == "json")
        {
            runs.push(read_json::<Run>(&entry.path())?);
        }
    }
    runs.sort_unstable_by_key(|r| {
        std::cmp::Reverse((
            r.started_at_unix_us
                .unwrap_or(r.started_at_unix.saturating_mul(1_000_000)),
            r.id,
        ))
    });
    Ok(runs)
}

pub(super) fn inspect(dir: &Path, config: &BotConfig) -> Result<Value> {
    let busy = match File::open(dir.join(".run.lock")) {
        Ok(lock) => match FileExt::try_lock_shared(&lock) {
            Ok(()) => false,
            Err(e) if e.kind() == ErrorKind::WouldBlock => true,
            Err(e) => return Err(e.into()),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    let latest = history(dir)?.into_iter().next();
    let session_id = load_session(dir, config)?.map(|s: Session| s.session_id);
    let status = if busy {
        "running"
    } else if latest.as_ref().is_some_and(|r| r.status == "running") {
        "interrupted"
    } else if session_id.is_some()
        || latest
            .as_ref()
            .is_some_and(|r| r.thread != "main" && r.session_id.is_some())
    {
        "idle"
    } else {
        "new"
    };
    Ok(json!({
        "id": config.id,
        "agent": config.agent,
        "model": config.model,
        "reasoningEffort": config.reasoning_effort,
        "profile": config.profile,
        "protectControl": config.protect_control,
        "systemPromptMode": config.system_prompt_mode,
        "status": status,
        "session_id": session_id,
        "triggers": config.triggers.keys().collect::<Vec<_>>(),
        "last_run": latest
    }))
}

pub(super) fn list(root: &Path) -> Result<Vec<Value>> {
    let mut directories = Vec::new();
    for entry in fs::read_dir(root.canonicalize()?)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && entry.path().join("bot.json").is_file() {
            directories.push(entry.path());
        }
    }
    directories.sort();
    Ok(directories
        .into_iter()
        .map(|dir| {
            let mut result = match load_config(&dir).and_then(|cfg| inspect(&dir, &cfg)) {
                Ok(info) => info,
                Err(_) => json!({"status": "invalid"}),
            };
            result["directory"] = json!(dir);
            result
        })
        .collect())
}
