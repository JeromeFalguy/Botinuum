use super::{
    BotConfig, Run, Session, automation, automation_delivery, chat, launch, load_config,
    load_session, scheduler,
};
use crate::store::Result;
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Trigger {
    #[serde(rename = "type")]
    pub kind: TriggerKind,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_check: Option<PreCheck>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<scheduler::Schedule>,
    #[serde(default)]
    pub thread: ThreadTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<automation_delivery::Destination>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum TriggerKind {
    Schedule,
    Event,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(tag = "type", deny_unknown_fields, rename_all = "camelCase")]
pub(super) enum ThreadTarget {
    #[default]
    Main,
    Existing {
        name: String,
    },
    New,
}

fn default_timeout() -> u64 {
    30
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", deny_unknown_fields, rename_all = "camelCase")]
pub(super) enum PreCheck {
    FileExists {
        path: PathBuf,
    },
    TodoOpen,
    Command {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(rename = "timeoutSeconds", default = "default_timeout")]
        timeout_seconds: u64,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct PrecheckReport {
    decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<automation_delivery::CommandReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl PrecheckReport {
    pub(super) fn bypassed() -> Self {
        Self {
            decision: "bypassed".into(),
            command: None,
            detail: None,
        }
    }

    pub(super) fn allowed(&self) -> Result<bool> {
        match self.decision.as_str() {
            "allowed" | "bypassed" => Ok(true),
            "skipped" => Ok(false),
            _ => Err(self
                .detail
                .clone()
                .unwrap_or_else(|| "Pré-check en échec.".into())
                .into()),
        }
    }
}

pub(super) fn validate_trigger(dir: &Path, name: &str, trigger: &Trigger) -> Result<()> {
    validate_trigger_shape(name, trigger)?;
    if let Some(check) = &trigger.pre_check {
        match check {
            PreCheck::FileExists { path }
                if path.as_os_str().is_empty()
                    || !path.components().all(|c| matches!(c, Component::Normal(_))) =>
            {
                return Err("Le pré-check attend un chemin relatif dans le dossier du bot.".into());
            }
            PreCheck::Command {
                command,
                args,
                timeout_seconds,
            } => {
                automation_delivery::validate_command(command, args, *timeout_seconds)?;
            }
            _ => {}
        }
    }
    if let ThreadTarget::Existing { name } = &trigger.thread {
        chat::base_state_path(dir, name, false)?;
    }
    if let Some(destination) = &trigger.destination {
        automation_delivery::validate_destination(dir, destination)?;
    }
    Ok(())
}

pub(super) fn validate_trigger_shape(name: &str, trigger: &Trigger) -> Result<()> {
    if !crate::valid_bot_name(name) {
        return Err("Nom de déclencheur invalide.".into());
    }
    if trigger.prompt.trim().is_empty() || trigger.prompt.len() > 32_768 {
        return Err("Le message de réveil doit être non vide et ne pas dépasser 32 Kio.".into());
    }
    if let Some(schedule) = &trigger.schedule {
        if trigger.kind != TriggerKind::Schedule {
            return Err("Le planning est réservé aux déclencheurs schedule.".into());
        }
        schedule.validate()?;
    }
    Ok(())
}

pub(super) fn is_paused(dir: &Path, config: &BotConfig, name: &str) -> Result<bool> {
    let control = automation::read_control(dir)?;
    let bot = control.bot.unwrap_or(config.paused);
    let trigger = config.triggers.get(name).ok_or("Déclencheur inconnu.")?;
    Ok(bot
        || control
            .triggers
            .get(name)
            .copied()
            .unwrap_or(trigger.paused))
}

impl PreCheck {
    pub(super) fn evaluate(
        &self,
        dir: &Path,
        work: &Path,
        db: &Path,
        config: &BotConfig,
        lock: &File,
    ) -> PrecheckReport {
        let mut report = PrecheckReport {
            decision: "error".into(),
            command: None,
            detail: None,
        };
        let result = match self {
            Self::Command {
                command,
                args,
                timeout_seconds,
            } => launch::Launch::prepare(dir, work.to_owned(), config, false)
                .and_then(|launch| launch.hold_lock(lock))
                .and_then(|launch| {
                    automation_delivery::execute_command(
                        &launch,
                        command,
                        args,
                        None,
                        *timeout_seconds,
                    )
                })
                .and_then(|result| {
                    use automation_delivery::CommandStatus;
                    let decision = match result.status {
                        CommandStatus::Succeeded => Ok(true),
                        CommandStatus::Failed if result.exit_code == Some(1) => Ok(false),
                        _ => Err("Pré-check : commande en erreur, arrêtée ou hors délai.".into()),
                    };
                    report.command = Some(result);
                    decision
                }),
            _ => self.allows(work, db, &config.id),
        };
        match result {
            Ok(true) => report.decision = "allowed".into(),
            Ok(false) => report.decision = "skipped".into(),
            Err(e) => {
                report.detail = Some(crate::visible(&e.to_string()).chars().take(1024).collect())
            }
        }
        report
    }

    fn allows(&self, dir: &Path, db: &Path, bot_id: &str) -> Result<bool> {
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
            Self::Command { .. } => unreachable!("command pre-check uses the protected launch"),
        }
    }
}

pub(super) fn history(dir: &Path) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    for entry in fs::read_dir(launch::child_dir(dir, "runs")?)? {
        let entry = entry?;
        if entry.file_type()?.is_file() && entry.path().extension().is_some_and(|ext| ext == "json")
        {
            let mut bytes = Vec::new();
            File::open(entry.path())?
                .take(524_289)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 524_288 {
                return Err("Journal de réveil trop volumineux.".into());
            }
            runs.push(serde_json::from_slice::<Run>(&bytes)?);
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

/// Enrich human-facing history with the authoritative delivery outbox. The
/// internal execution/deduplication journal remains independent; a crash
/// between delivery publication and journal refresh cannot show stale errors.
pub(super) fn apply_delivery_status(run: &mut Run, report: &automation_delivery::DeliveryReport) {
    use automation_delivery::DeliveryStatus;
    run.delivery_status = Some(report.status);
    match report.status {
        DeliveryStatus::Delivered => run.delivery_error = None,
        DeliveryStatus::Failed => {
            run.delivery_error = Some(format!(
                "Livraison non confirmée (tentative {}).",
                report.attempts
            ));
        }
        DeliveryStatus::Pending | DeliveryStatus::Sending => {}
    }
}

pub(super) fn refresh_delivery(dir: &Path, run: &mut Run) -> Result<()> {
    // Limit outbox read to the journal row being displayed, rather than
    // opening all historical responses at every status/history operation.
    if run.trigger_name.is_some() {
        match automation_delivery::read_report(dir, run.id) {
            Ok(Some(report)) => apply_delivery_status(run, &report),
            Ok(None) => {}
            Err(_) if automation_delivery::read_recovery(dir, run.id)?.is_some() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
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
    let mut latest = history(dir)?.into_iter().next();
    if let Some(run) = &mut latest {
        refresh_delivery(dir, run)?;
    }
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
    let control = automation::read_control(dir)?;
    let paused = control.bot.unwrap_or(config.paused);
    let paused_triggers: Vec<_> = config
        .triggers
        .iter()
        .filter(|(name, trigger)| {
            control
                .triggers
                .get(*name)
                .copied()
                .unwrap_or(trigger.paused)
        })
        .map(|(name, _)| name)
        .collect();
    Ok(json!({
        "id": config.id,
        "paused": paused,
        "paused_triggers": paused_triggers,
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
