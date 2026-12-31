//! Named conversations reuse the bot's mission, workspace, profile and todo.
//! The existing main session remains in state.json for compatibility.
use super::{
    Agent, BotConfig, Run, Wake, chat_queue, claude_interactive, codex, launch, load_config,
    load_session_at, ops, put_json, read_json, run_lock, try_run_lock, unix_time, wake_locked,
    work_and_db,
};
use crate::{store::Result, valid_bot_name};
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Subcommand)]
pub enum ChatCommand {
    /// Ouvrir le terminal natif du moteur (pièces jointes, relances et permissions natives).
    Open {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "main")]
        thread: String,
    },
    /// Créer un fil distinct, à ouvrir ensuite avec chat open.
    New {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        name: String,
    },
    /// Lister les conversations et leur état d'archivage.
    List {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Archiver un fil sans supprimer l'identifiant ni l'historique du moteur.
    Archive {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        thread: String,
    },
    /// Rouvrir un fil avec son contexte précédent.
    Reopen {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        thread: String,
    },
    /// Lire les résultats d’automatisations livrés à ce fil (sans appel moteur).
    Results {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "main")]
        thread: String,
        #[arg(long)]
        json: bool,
    },
    /// Envoyer un message ; s'il y a un tour actif, mettre en file.
    Send {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, default_value = "main")]
        thread: String,
        #[arg(long)]
        prompt: String,
        #[arg(long)]
        json: bool,
    },
    /// Consulter les messages en file, les réponses et les échecs.
    Queue {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Traiter les messages en attente (ex. après un arrêt brutal).
    Drain {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Relancer explicitement un message en échec ou interrompu (risque d'effets déjà appliqués).
    Retry {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    name: String,
    archived: bool,
    created_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worktree: Option<super::task_worktree::Binding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    group: Option<Uuid>,
}

pub(super) fn main_thread() -> String {
    "main".into()
}

fn validate_thread(name: &str) -> Result<()> {
    if !valid_bot_name(name) {
        return Err("Nom de fil invalide (1–60 caractères alphanumériques, - ou _).".into());
    }
    Ok(())
}

fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => super::sync_dir(
            path.parent()
                .ok_or("Dossier parent de conversation absent.")?,
        ),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(path)?.is_dir() => {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn metadata(dir: &Path, name: &str) -> Result<Option<Metadata>> {
    validate_thread(name)?;
    let root = dir.join("chats");
    let path = root.join(name);
    for p in [&root, &path] {
        match fs::symlink_metadata(p) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(format!("{} doit être un dossier et non un lien.", p.display()).into());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
    let file = path.join("meta.json");
    if !fs::symlink_metadata(&file)?.is_file() {
        return Err("Les métadonnées du fil doivent être un fichier ordinaire.".into());
    }
    let meta: Metadata = read_json(&file)?;
    if meta.name != name {
        return Err("Nom du fil incohérent dans ses métadonnées.".into());
    }
    Ok(Some(meta))
}

pub(super) fn base_state_path(dir: &Path, name: &str, allow_archived: bool) -> Result<PathBuf> {
    let meta = metadata(dir, name)?;
    if meta.as_ref().is_some_and(|m| m.archived) && !allow_archived {
        return Err(format!("Fil {name} archivé ; utilise bot chat reopen.").into());
    }
    if name == "main" {
        return Ok(dir.join("state.json"));
    }
    if meta.is_none() {
        return Err(format!("Fil inconnu : {name}. Utilise bot chat new.").into());
    }
    Ok(dir.join("chats").join(name).join("state.json"))
}

pub(super) fn state_path(
    dir: &Path,
    config: &BotConfig,
    name: &str,
    allow_archived: bool,
) -> Result<PathBuf> {
    Ok(super::engine_switch::active_path(
        &base_state_path(dir, name, allow_archived)?,
        config,
    ))
}

fn set_metadata(dir: &Path, meta: &Metadata) -> Result<()> {
    let root = dir.join("chats");
    private_dir(&root)?;
    let thread = root.join(&meta.name);
    match fs::symlink_metadata(&thread) {
        Ok(m) if m.is_dir() => put_json(&thread.join("meta.json"), meta),
        Ok(_) => Err("Le dossier du fil doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Publish the directory and its metadata together, not a half-created fil.
            let temp = tempfile::Builder::new().prefix(".new-").tempdir_in(&root)?;
            put_json(&temp.path().join("meta.json"), meta)?;
            fs::rename(temp.path(), thread)?;
            super::sync_dir(&root)?;
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn thread_names(dir: &Path) -> Result<Vec<(String, bool)>> {
    let mut names = vec![main_thread()];
    let root = dir.join("chats");
    match fs::symlink_metadata(&root) {
        Ok(m) if m.is_dir() => {
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    return Err("Entrée de conversations invalide (lien ou fichier).".into());
                }
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "Nom de fil non UTF-8.")?;
                if name.starts_with(".new-") {
                    continue; // An interrupted temp directory is not a conversation.
                }
                validate_thread(&name)?;
                if name != "main" {
                    names.push(name);
                }
            }
        }
        Ok(_) => return Err("chats/ doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    names[1..].sort();
    names
        .into_iter()
        .map(|name| {
            let archived = metadata(dir, &name)?.is_some_and(|m| m.archived);
            Ok((name, archived))
        })
        .collect()
}

pub(super) fn create_thread_locked(dir: &Path, name: &str) -> Result<()> {
    validate_thread(name)?;
    if name == "main"
        || super::task_worktree::reserved_thread(name)
        || reserved_group_thread(name)
        || metadata(dir, name)?.is_some()
    {
        return Err("Ce fil existe déjà.".into());
    }
    set_metadata(
        dir,
        &Metadata {
            name: name.into(),
            archived: false,
            created_at_unix: unix_time()?,
            worktree: None,
            group: None,
        },
    )
}

/// Only the owner path creates a reserved task thread. Persist the workspace
/// binding together with the thread metadata, not alongside mutable work/.
pub(super) fn ensure_worktree_thread_locked(
    dir: &Path,
    name: &str,
    binding: &super::task_worktree::Binding,
    reopen: bool,
) -> Result<()> {
    validate_thread(name)?;
    if !super::task_worktree::reserved_thread(name) {
        return Err("Nom de fil de travail invalide.".into());
    }
    match metadata(dir, name)? {
        Some(mut meta) => {
            if meta.worktree.as_ref() != Some(binding) {
                return Err(
                    "Ce fil existe avec une autre association de worktree ; aucun remplacement."
                        .into(),
                );
            }
            if meta.archived {
                if !reopen {
                    return Err("Le fil de travail est archivé ; ouvre-le explicitement.".into());
                }
                meta.archived = false;
                set_metadata(dir, &meta)?;
            }
            Ok(())
        }
        None => set_metadata(
            dir,
            &Metadata {
                name: name.into(),
                archived: false,
                created_at_unix: unix_time()?,
                worktree: Some(binding.clone()),
                group: None,
            },
        ),
    }
}
/// Reserve the generated group thread namespace; old ordinary threads are
/// otherwise unaffected. The exact owner group binding is never replaced.
fn reserved_group_thread(name: &str) -> bool {
    name.strip_prefix("group-")
        .is_some_and(|s| s.len() == 32 && Uuid::parse_str(s).is_ok())
}

pub(super) fn verify_group_thread(dir: &Path, name: &str, group: Uuid) -> Result<()> {
    if name != format!("group-{}", group.simple())
        || !metadata(dir, name)?.is_some_and(|m| m.group == Some(group) && m.worktree.is_none())
    {
        return Err("Fil de groupe absent ou associé à un autre contexte.".into());
    }
    Ok(())
}

pub(super) fn ensure_group_thread_locked(dir: &Path, name: &str, group: Uuid) -> Result<()> {
    if name != format!("group-{}", group.simple()) {
        return Err("Nom de fil de groupe invalide.".into());
    }
    if metadata(dir, name)?.is_some() {
        return verify_group_thread(dir, name, group);
    }
    set_metadata(
        dir,
        &Metadata {
            name: name.into(),
            archived: false,
            created_at_unix: unix_time()?,
            worktree: None,
            group: Some(group),
        },
    )
}

pub(super) fn workspace_for_thread(
    dir: &Path,
    config: &BotConfig,
    name: &str,
    db: &Path,
) -> Result<Option<super::task_worktree::Verified>> {
    let meta = metadata(dir, name)?;
    match meta.and_then(|m| m.worktree) {
        Some(binding) => {
            let code = super::task_worktree::verify_thread(dir, config, &binding)?;
            if code.db != db {
                return Err("Base de todo différente de celle du worktree.".into());
            }
            Ok(Some(code))
        }
        None => Ok(None),
    }
}

pub(super) fn list(dir: &Path, config: &BotConfig) -> Result<Vec<serde_json::Value>> {
    let runs = ops::history(dir)?;
    thread_names(dir)?
        .into_iter()
        .map(|(name, _)| {
            let session = load_session_at(&state_path(dir, config, &name, true)?, config)?;
            let refs =
                super::engine_switch::session_refs(&base_state_path(dir, &name, true)?, config)?;
            let meta = metadata(dir, &name)?;
            let mut last_run = runs.iter().find(|r| r.thread == name).cloned();
            if let Some(run) = &mut last_run {
                ops::refresh_delivery(dir, run)?;
            }
            Ok(json!({
                "name": name,
                "archived": meta.as_ref().is_some_and(|m| m.archived),
                "session_id": session.map(|s| s.session_id),
                "worktree": meta.as_ref().and_then(|m| m.worktree.as_ref()),
                "group": meta.as_ref().and_then(|m| m.group),
                "engine_sessions": refs,
                "created_at_unix": meta.map(|m| m.created_at_unix),
                "last_run": last_run
            }))
        })
        .collect()
}

fn open(dir: &Path, db: Option<&Path>, thread: &str) -> Result<()> {
    let lock = run_lock(dir)?;
    let result = open_locked(dir, db, thread, &lock);
    drain_and_unlock(dir, lock)?;
    result
}

pub(super) fn open_locked(dir: &Path, db: Option<&Path>, thread: &str, lock: &File) -> Result<()> {
    let config = load_config(dir)?;
    let state_path = state_path(dir, &config, thread, false)?;
    let (work, db) = work_and_db(dir, &config, db)?;
    let code_workspace = workspace_for_thread(dir, &config, thread, &db)?;
    let mut session = load_session_at(&state_path, &config)?;
    let started = SystemTime::now().duration_since(UNIX_EPOCH)?;
    let mut run = Run {
        id: Uuid::new_v4(),
        agent: Some(config.agent),
        trigger: "chat".into(),
        thread: thread.to_owned(),
        trigger_name: None,
        event_id: None,
        started_at_unix: started.as_secs(),
        scheduled_at_unix: None,
        original_at_unix: None,
        retry_of: None,
        precheck: None,
        delivery_error: None,
        delivery_status: None,
        started_at_unix_us: Some(started.as_micros().try_into()?),
        finished_at_unix: None,
        mode: if session.is_some() { "resume" } else { "start" }.into(),
        session_id: session.as_ref().map(|s| s.session_id),
        status: "running".into(),
    };
    super::memory_history::before_run(dir, &work, run.id)?;
    super::sync_dir(dir)?;
    let log =
        launch::child_dir(dir, "runs")?.join(format!("{}-{}.json", run.started_at_unix, run.id));
    put_json(&log, &run)?;
    let result = launch::Launch::prepare(dir, work.clone(), &config, false)
        .and_then(|launch| launch.with_code_workspace(code_workspace))
        .and_then(|launch| launch.hold_lock(lock))
        .and_then(|launch| {
            let observation = super::native_permissions::Observation::start(&work, run.id)?;
            match config.agent {
                Agent::Claude => claude_interactive::interactive(
                    dir,
                    &launch,
                    &db,
                    &config,
                    &state_path,
                    &mut session,
                    &observation,
                ),
                Agent::Codex => codex::interactive(
                    dir,
                    &launch,
                    &db,
                    &config,
                    &state_path,
                    &mut session,
                    &observation,
                ),
            }
        });
    if let Err(error) = super::memory_history::capture(dir, &work, Some(run.id), "after-chat") {
        eprintln!(
            "Historique mémoire : {}",
            crate::visible(&error.to_string())
        );
    }
    run.session_id = if state_path.is_file() {
        session.as_ref().map(|s| s.session_id)
    } else {
        None
    };
    run.finished_at_unix = Some(unix_time()?);
    run.status = if result.is_ok() {
        "succeeded"
    } else {
        "failed"
    }
    .into();
    put_json(&log, &run)?;
    result
}

/// Release the run lock while holding the queue lock after observing the queue empty.
/// Senders take the queue lock before enqueueing and attempting the run lock (nonblocking).
/// This prevents the last message from being stranded at a normal turn boundary.
pub(super) fn drain_and_unlock(dir: &Path, run_lock: File) -> Result<()> {
    let mut promoted_worktrees = false;
    loop {
        let queue_lock = chat_queue::lock(dir)?;
        if !promoted_worktrees {
            if let Err(e) = super::task_worktree::promote(dir) {
                eprintln!(
                    "Délégations de worktree non admises : {}",
                    crate::visible(&e.to_string())
                );
            }
            promoted_worktrees = true;
        }
        let Some(pending) = chat_queue::next(dir)? else {
            // A completed engine can leave a background helper holding a
            // duplicate descriptor. Release their shared lock explicitly on
            // normal completion; on a crash the engine retains the lock.
            fs2::FileExt::unlock(&run_lock)?;
            drop(run_lock);
            drop(queue_lock);
            return Ok(());
        };
        // An answer may have been committed immediately before a crash in
        // the task DB transaction. Reconcile before claiming the engine turn.
        let reconciled = super::task_decisions::reconcile_answer(dir, &pending)
            .and_then(|_| super::task_transfer::reconcile_incoming(dir, &pending));
        let pending = chat_queue::claim(dir, pending.id)?;
        if let Err(err) = reconciled {
            chat_queue::finish(dir, pending.id, "failed", Some(&err.to_string()))?;
            continue;
        }
        drop(queue_lock);
        let result = wake_locked(
            dir,
            pending.db.as_deref(),
            Wake::Manual(pending.prompt),
            &pending.thread,
            None,
            &run_lock,
        );
        let queue_lock = chat_queue::lock(dir)?;
        match result {
            Ok(answer) => chat_queue::finish(dir, pending.id, "succeeded", answer.as_deref())?,
            Err(err) => chat_queue::finish(dir, pending.id, "failed", Some(&err.to_string()))?,
        }
        drop(queue_lock);
    }
}

pub(super) fn execute(command: ChatCommand, db: Option<&Path>) -> Result<()> {
    match command {
        ChatCommand::Open { dir, thread } => open(&dir.canonicalize()?, db, &thread),
        ChatCommand::New { dir, name } => {
            let dir = dir.canonicalize()?;
            let queue_lock = chat_queue::lock(&dir)?;
            let lock = run_lock(&dir)?;
            load_config(&dir)?;
            validate_thread(&name)?;
            if name == "main"
                || super::task_worktree::reserved_thread(&name)
                || reserved_group_thread(&name)
                || metadata(&dir, &name)?.is_some()
            {
                return Err("Ce fil existe déjà.".into());
            }
            let result = set_metadata(
                &dir,
                &Metadata {
                    name,
                    archived: false,
                    created_at_unix: unix_time()?,
                    worktree: None,
                    group: None,
                },
            );
            drop(lock);
            drop(queue_lock);
            result
        }
        ChatCommand::List { dir, json } => {
            let dir = dir.canonicalize()?;
            let chats = list(&dir, &load_config(&dir)?)?;
            if json {
                println!("{}", serde_json::to_string(&chats)?);
            } else {
                for chat in chats {
                    println!(
                        "{} : {} ({})",
                        chat["name"].as_str().unwrap_or("?"),
                        if chat["archived"] == true {
                            "archivé"
                        } else {
                            "actif"
                        },
                        chat["session_id"].as_str().unwrap_or("nouveau")
                    );
                }
            }
            Ok(())
        }
        ChatCommand::Results { dir, thread, json } => {
            let dir = dir.canonicalize()?;
            base_state_path(&dir, &thread, true)?;
            super::automation::thread_results(&dir, &thread, json)
        }
        ChatCommand::Archive { dir, thread } => set_archived(&dir.canonicalize()?, &thread, true),
        ChatCommand::Reopen { dir, thread } => set_archived(&dir.canonicalize()?, &thread, false),
        ChatCommand::Send {
            dir,
            thread,
            prompt,
            json: as_json,
        } => {
            let dir = dir.canonicalize()?;
            let queue_lock = chat_queue::lock(&dir)?;
            let config = load_config(&dir)?;
            let (_, db) = work_and_db(&dir, &config, db)?;
            state_path(&dir, &config, &thread, false)?;
            // A real lock error must not leave a message the caller believes
            // was rejected. A busy lock (None) is a normal submission.
            let lock = try_run_lock(&dir)?;
            let id = chat_queue::enqueue(&dir, &thread, &prompt, Some(&db))?;
            drop(queue_lock);
            match lock {
                Some(lock) => {
                    drain_and_unlock(&dir, lock)?;
                    let _queue_lock = chat_queue::lock(&dir)?;
                    let record =
                        chat_queue::record(&dir, id)?.ok_or("Message absent de la file.")?;
                    if as_json {
                        println!("{}", serde_json::to_string(&record)?);
                    } else {
                        println!("{}", record.details.as_deref().unwrap_or(&record.status));
                    }
                    if record.status != "succeeded" {
                        return Err("Le message n'a pas abouti ; consulte chat queue.".into());
                    }
                }
                None => {
                    if as_json {
                        println!("{}", json!({"id": id, "status": "queued"}));
                    } else {
                        println!("Message mis en file : {id}.");
                    }
                }
            }
            Ok(())
        }
        ChatCommand::Queue { dir, json } => {
            let dir = dir.canonicalize()?;
            load_config(&dir)?;
            let _lock = chat_queue::lock(&dir)?;
            let records = chat_queue::records(&dir)?;
            if json {
                println!("{}", serde_json::to_string(&records)?);
            } else {
                for record in records {
                    println!(
                        "{} {} {}",
                        record.pending.id, record.pending.thread, record.status
                    );
                }
            }
            Ok(())
        }
        ChatCommand::Drain { dir } => {
            let dir = dir.canonicalize()?;
            load_config(&dir)?;
            let lock = run_lock(&dir)?;
            drain_and_unlock(&dir, lock)
        }
        ChatCommand::Retry { dir, id } => {
            let dir = dir.canonicalize()?;
            let queue_lock = chat_queue::lock(&dir)?;
            let lock = run_lock(&dir)?;
            let config = load_config(&dir)?;
            let previous = chat_queue::record(&dir, id)?.ok_or("Message inconnu.")?;
            state_path(&dir, &config, &previous.pending.thread, false)?;
            let new_id = chat_queue::retry(&dir, id)?;
            println!("Message relancé : {new_id}.");
            drop(queue_lock);
            drain_and_unlock(&dir, lock)
        }
    }
}

fn set_archived(dir: &Path, thread: &str, archived: bool) -> Result<()> {
    let queue_lock = chat_queue::lock(dir)?;
    let lock = run_lock(dir)?;
    let config = load_config(dir)?;
    state_path(dir, &config, thread, true)?;
    if archived && chat_queue::list(dir)?.iter().any(|p| p.thread == thread) {
        return Err("Fil avec des messages en attente ; traite la file avant l'archivage.".into());
    }
    let mut meta = metadata(dir, thread)?.unwrap_or(Metadata {
        name: thread.to_owned(),
        archived: false,
        created_at_unix: unix_time()?,
        worktree: None,
        group: None,
    });
    meta.archived = archived;
    let result = set_metadata(dir, &meta);
    drop(lock);
    drop(queue_lock);
    result
}
