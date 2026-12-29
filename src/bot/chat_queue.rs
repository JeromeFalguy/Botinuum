//! Durable manual-message queue shared by the bot's conversations.
//!
//! The caller holds `lock()` across queue operations. In particular, keep that
//! lock while releasing the global execution lock when the queue is empty, so
//! a concurrent submitter can always either start a drainer or find a running
//! one. Only the holder of the global execution lock may claim, finish or retry
//! an entry. A claim is committed *before* invoking the engine; interruption
//! or death after a claim leaves a visible running record, never auto-replayed.
use crate::{store::Result, valid_bot_name};
use fs2::FileExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const QUEUE_DIR: &str = "chat-queue";
const MAX_TEXT: usize = 65_536;
const MAX_PATH: usize = 4_096;
const DB_NAME: &str = "items.sqlite";

#[derive(Clone, Debug, Serialize)]
pub(super) struct Pending {
    pub id: Uuid,
    pub thread: String,
    pub prompt: String,
    pub db: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
pub(super) struct Record {
    #[serde(flatten)]
    pub pending: Pending,
    pub status: String,
    pub details: Option<String>,
    pub queued_at_unix: u64,
    pub finished_at_unix: Option<u64>,
    pub retry_of: Option<Uuid>,
}

fn queue_dir(dir: &Path) -> PathBuf {
    dir.join(QUEUE_DIR)
}

fn check_private(metadata: &fs::Metadata, path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(format!("Permissions trop larges sur {}.", path.display()).into());
        }
    }
    #[cfg(not(unix))]
    let _ = (metadata, path);
    Ok(())
}

fn ensure_dir(dir: &Path) -> Result<PathBuf> {
    let path = queue_dir(dir);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&path) {
        Ok(_) => super::sync_dir(dir)?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.is_dir() {
        return Err("Le dossier de file d'attente doit être un dossier ordinaire.".into());
    }
    check_private(&metadata, &path)?;
    Ok(path)
}

fn check_regular(path: &Path, private: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {
            if private {
                check_private(&m, path)?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err(format!("Lien physique interdit : {}.", path.display()).into());
                }
            }
            Ok(true)
        }
        Ok(_) => Err(format!("Fichier ordinaire requis : {}.", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn private_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    options
}

/// Serialize submit/empty-handoff. The lock order is run lock, then queue
/// lock, except that a submitter holding queue lock may only *try* the run
/// lock; it must never wait for the run lock while holding queue lock.
pub(super) fn lock(dir: &Path) -> Result<File> {
    let path = ensure_dir(dir)?.join("queue.lock");
    check_regular(&path, true)?;
    let file = private_options().create(true).open(&path)?;
    if !file.metadata()?.is_file() {
        return Err("Le verrou de file d'attente doit être un fichier ordinaire.".into());
    }
    check_private(&file.metadata()?, &path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn db_path(dir: &Path, create: bool) -> Result<Option<PathBuf>> {
    let folder = if create {
        ensure_dir(dir)?
    } else {
        let path = queue_dir(dir);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => check_private(&m, &path)?,
            Ok(_) => return Err("Dossier de file d'attente invalide.".into()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        path
    };
    let path = folder.join(DB_NAME);
    // SQLite's rollback journal is in the same private directory. Never follow
    // a symlink (or hard link) in its database or known sidecar paths.
    for suffix in ["-journal", "-wal", "-shm"] {
        check_regular(&folder.join(format!("{DB_NAME}{suffix}")), false)?;
    }
    if !check_regular(&path, true)? {
        if !create {
            return Ok(None);
        }
        private_options().create_new(true).open(&path)?.sync_all()?;
        super::sync_dir(&folder)?;
    }
    Ok(Some(path))
}

fn open(dir: &Path, create: bool) -> Result<Option<Connection>> {
    let Some(path) = db_path(dir, create)? else {
        return Ok(None);
    };
    // READ_WRITE even for an inspection so SQLite can recover a hot rollback
    // journal after process death. Initialize the schema under the queue lock
    // on every open: the creator may have died just after creating the file.
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch("PRAGMA synchronous=FULL;")?;
    conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS messages (
                id TEXT PRIMARY KEY NOT NULL,
                seq INTEGER NOT NULL UNIQUE,
                thread TEXT NOT NULL,
                prompt TEXT NOT NULL,
                db TEXT,
                status TEXT NOT NULL CHECK(status IN ('pending','running','succeeded','failed','interrupted')),
                details TEXT,
                queued_at_unix INTEGER NOT NULL,
                finished_at_unix INTEGER,
                retry_of TEXT UNIQUE REFERENCES messages(id)
            );
            CREATE INDEX IF NOT EXISTS messages_pending ON messages(status, seq);",
    )?;
    Ok(Some(conn))
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

fn next_sequence(conn: &Connection) -> Result<i64> {
    let last: i64 = conn.query_row("SELECT COALESCE(MAX(seq),0) FROM messages", [], |r| {
        r.get(0)
    })?;
    last.checked_add(1)
        .ok_or_else(|| "La séquence de file d'attente est épuisée.".into())
}

fn absolute_db(db: Option<&Path>) -> Result<Option<String>> {
    db.map(|p| {
        let p = std::path::absolute(p)?;
        let text = p.to_str().ok_or("Chemin de todo non UTF-8.")?;
        if text.len() > MAX_PATH {
            return Err("Chemin de todo trop long.".into());
        }
        Ok(text.to_owned())
    })
    .transpose()
}

pub(super) fn enqueue(dir: &Path, thread: &str, prompt: &str, db: Option<&Path>) -> Result<Uuid> {
    enqueue_id(dir, thread, prompt, db, Uuid::new_v4())
}

/// Publish a stable message identifier, or confirm that the identical delivery
/// was already accepted. Caller holds the queue lock. Never replays a claim.
pub(super) fn enqueue_id(
    dir: &Path,
    thread: &str,
    prompt: &str,
    db: Option<&Path>,
    id: Uuid,
) -> Result<Uuid> {
    if !valid_bot_name(thread) {
        return Err("Nom de fil invalide.".into());
    }
    if prompt.trim().is_empty() || prompt.len() > MAX_TEXT {
        return Err("Message vide ou supérieur à 64 Kio.".into());
    }
    let db = absolute_db(db)?;
    let mut conn = open(dir, true)?.ok_or("File d'attente indisponible.")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT thread,prompt,db FROM messages WHERE id=?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    if let Some((old_thread, old_prompt, old_db)) = existing {
        if old_thread != thread || old_prompt != prompt || old_db != db {
            return Err("Identifiant de message déjà utilisé avec un contenu différent.".into());
        }
        return Ok(id);
    }
    let seq = next_sequence(&tx)?;
    tx.execute(
        "INSERT INTO messages(id,seq,thread,prompt,db,status,queued_at_unix)
         VALUES(?1,?2,?3,?4,?5,'pending',?6)",
        params![id.to_string(), seq, thread, prompt, db, now()?],
    )?;
    tx.commit()?;
    Ok(id)
}

fn parse_uuid(id: &str, column: usize) -> rusqlite::Result<Uuid> {
    Uuid::parse_str(id).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn pending_row(row: &Row<'_>) -> rusqlite::Result<Pending> {
    let id: String = row.get(0)?;
    let id = parse_uuid(&id, 0)?;
    Ok(Pending {
        id,
        thread: row.get(1)?,
        prompt: row.get(2)?,
        db: row.get::<_, Option<String>>(3)?.map(PathBuf::from),
    })
}

pub(super) fn list(dir: &Path) -> Result<Vec<Pending>> {
    let Some(conn) = open(dir, false)? else {
        return Ok(Vec::new());
    };
    let mut stmt = conn
        .prepare("SELECT id,thread,prompt,db FROM messages WHERE status='pending' ORDER BY seq")?;
    Ok(stmt
        .query_map([], pending_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn has_unsettled(dir: &Path) -> Result<bool> {
    let Some(conn) = open(dir, false)? else {
        return Ok(false);
    };
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE status IN ('pending','running'))",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn next(dir: &Path) -> Result<Option<Pending>> {
    let Some(conn) = open(dir, false)? else {
        return Ok(None);
    };
    Ok(conn
        .query_row(
            "SELECT id,thread,prompt,db FROM messages WHERE status='pending' ORDER BY seq LIMIT 1",
            [],
            pending_row,
        )
        .optional()?)
}

fn record_row(r: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        pending: pending_row(r)?,
        status: r.get(4)?,
        details: r.get(5)?,
        queued_at_unix: r.get(6)?,
        finished_at_unix: r.get(7)?,
        retry_of: r
            .get::<_, Option<String>>(8)?
            .as_deref()
            .map(|id| parse_uuid(id, 8))
            .transpose()?,
    })
}

pub(super) fn record(dir: &Path, id: Uuid) -> Result<Option<Record>> {
    let Some(conn) = open(dir, false)? else {
        return Ok(None);
    };
    Ok(conn
        .query_row(
            "SELECT id,thread,prompt,db,status,details,queued_at_unix,finished_at_unix,retry_of
             FROM messages WHERE id=?1",
            [id.to_string()],
            record_row,
        )
        .optional()?)
}

pub(super) fn records(dir: &Path) -> Result<Vec<Record>> {
    let Some(conn) = open(dir, false)? else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(
        "SELECT id,thread,prompt,db,status,details,queued_at_unix,finished_at_unix,retry_of
         FROM messages ORDER BY seq",
    )?;
    Ok(stmt
        .query_map([], record_row)?
        .collect::<rusqlite::Result<_>>()?)
}

/// Only the oldest pending message may be claimed. Running messages are
/// intentionally excluded after a crash (their effects may already exist).
pub(super) fn claim(dir: &Path, id: Uuid) -> Result<Pending> {
    let mut conn = open(dir, false)?.ok_or("File d'attente inexistante.")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let pending = tx
        .query_row(
            "SELECT id,thread,prompt,db FROM messages WHERE status='pending' ORDER BY seq LIMIT 1",
            [],
            pending_row,
        )
        .optional()?
        .ok_or("Aucun message en attente.")?;
    if pending.id != id {
        return Err("Ce message n'est pas le premier de la file d'attente.".into());
    }
    let affected = tx.execute(
        "UPDATE messages SET status='running' WHERE id=?1 AND status='pending'",
        [id.to_string()],
    )?;
    if affected != 1 {
        return Err("Impossible de réserver le message.".into());
    }
    tx.commit()?;
    Ok(pending)
}

fn bounded_details(details: &str) -> String {
    if details.len() <= MAX_TEXT {
        return details.to_owned();
    }
    const SUFFIX: &str = "\n[Résultat tronqué]";
    let mut stop = MAX_TEXT - SUFFIX.len();
    while !details.is_char_boundary(stop) {
        stop -= 1;
    }
    format!("{}{SUFFIX}", &details[..stop])
}

pub(super) fn finish(dir: &Path, id: Uuid, status: &str, details: Option<&str>) -> Result<()> {
    if !matches!(status, "succeeded" | "failed" | "interrupted") {
        return Err("État final de message invalide.".into());
    }
    let conn = open(dir, false)?.ok_or("File d'attente inexistante.")?;
    let affected = conn.execute(
        "UPDATE messages SET status=?2,details=?3,finished_at_unix=?4
         WHERE id=?1 AND status='running'",
        params![id.to_string(), status, details.map(bounded_details), now()?],
    )?;
    if affected != 1 {
        return Err("Le message n'est pas en cours.".into());
    }
    Ok(())
}

/// Explicit retry only, while holding the execution lock. A retry is a new
/// attempt with a new UUID and may repeat the prior attempt's side effects.
/// Preserve the prior attempt's diagnostics; reject repeated retries of the
/// same attempt. An abandoned running entry becomes an interrupted record.
pub(super) fn retry(dir: &Path, id: Uuid) -> Result<Uuid> {
    let mut conn = open(dir, false)?.ok_or("File d'attente inexistante.")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let seq = next_sequence(&tx)?;
    let previous = id.to_string();
    let new_id = Uuid::new_v4();
    let timestamp = now()?;
    let affected = tx.execute(
        "INSERT INTO messages(id,seq,thread,prompt,db,status,queued_at_unix,retry_of)
         SELECT ?1,?2,thread,prompt,db,'pending',?3,id FROM messages
         WHERE id=?4 AND status IN ('running','failed','interrupted')
           AND NOT EXISTS(SELECT 1 FROM messages AS child WHERE child.retry_of=?4)",
        params![new_id.to_string(), seq, timestamp, previous],
    )?;
    if affected != 1 {
        return Err(
            "Seuls les messages échoués ou interrompus non encore relancés peuvent être relancés."
                .into(),
        );
    }
    tx.execute(
        "UPDATE messages SET status='interrupted',finished_at_unix=?2,
            details='Exécution abandonnée : résultat inconnu.'
         WHERE id=?1 AND status='running'",
        params![previous, timestamp],
    )?;
    tx.commit()?;
    Ok(new_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn fifo_across_reopens_and_result_history() {
        let t = tempdir().unwrap();
        let dir = t.path();
        assert!(list(dir).unwrap().is_empty());
        assert!(records(dir).unwrap().is_empty());
        assert!(next(dir).unwrap().is_none());
        assert!(record(dir, Uuid::new_v4()).unwrap().is_none());
        let a = {
            let _guard = lock(dir).unwrap();
            enqueue(dir, "main", "one", None).unwrap()
        };
        let b = {
            let _guard = lock(dir).unwrap();
            enqueue(dir, "task", "two", Some(Path::new("todo.sqlite"))).unwrap()
        };
        let _guard = lock(dir).unwrap();
        let queue = list(dir).unwrap();
        assert_eq!(queue.iter().map(|p| p.id).collect::<Vec<_>>(), vec![a, b]);
        assert!(queue[1].db.as_ref().unwrap().is_absolute());
        assert_eq!(next(dir).unwrap().unwrap().id, a);
        assert!(claim(dir, b).is_err());
        assert_eq!(claim(dir, a).unwrap().prompt, "one");
        assert_eq!(list(dir).unwrap()[0].id, b);
        assert_eq!(next(dir).unwrap().unwrap().id, b);
        finish(dir, a, "succeeded", Some("answer")).unwrap();
        assert_eq!(records(dir).unwrap()[0].details.as_deref(), Some("answer"));
        assert_eq!(
            record(dir, a).unwrap().unwrap().details.as_deref(),
            Some("answer")
        );
        assert!(finish(dir, a, "failed", None).is_err());
        assert!(retry(dir, a).is_err());
        assert_eq!(claim(dir, b).unwrap().thread, "task");
        finish(dir, b, "failed", Some("error")).unwrap();
        assert!(list(dir).unwrap().is_empty());
        assert!(next(dir).unwrap().is_none());
    }

    #[test]
    fn a_crashed_claim_is_not_replayed_but_can_be_explicitly_retried_at_tail() {
        let t = tempdir().unwrap();
        let dir = t.path();
        let a;
        let b;
        {
            let _guard = lock(dir).unwrap();
            a = enqueue(dir, "main", "one", None).unwrap();
            b = enqueue(dir, "task", "two", None).unwrap();
            claim(dir, a).unwrap();
        }
        // New owner after previous process death.
        let _guard = lock(dir).unwrap();
        assert_eq!(list(dir).unwrap()[0].id, b);
        assert_eq!(records(dir).unwrap()[0].status, "running");
        assert!(claim(dir, a).is_err());
        let retried = retry(dir, a).unwrap();
        assert_ne!(retried, a);
        assert!(retry(dir, a).is_err());
        assert_eq!(records(dir).unwrap()[0].status, "interrupted");
        assert_eq!(records(dir).unwrap()[2].retry_of, Some(a));
        assert_eq!(
            list(dir).unwrap().iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![b, retried]
        );
        claim(dir, b).unwrap();
        finish(dir, b, "interrupted", None).unwrap();
        assert!(retry(dir, b).is_ok());
    }

    #[test]
    fn recovers_empty_database_after_crash_before_schema_initialization() {
        let t = tempdir().unwrap();
        let dir = t.path();
        let _guard = lock(dir).unwrap();
        let db = db_path(dir, true).unwrap().unwrap();
        assert_eq!(db.metadata().unwrap().len(), 0);
        assert!(list(dir).unwrap().is_empty());
        let id = enqueue(dir, "main", "one", None).unwrap();
        assert_eq!(list(dir).unwrap()[0].id, id);
    }

    #[test]
    fn concurrent_submitters_are_serialized_in_commit_order() {
        use std::sync::{Barrier, Mutex};
        use std::thread;
        let t = tempdir().unwrap();
        let dir = t.path();
        let barrier = Barrier::new(8);
        let accepted = Mutex::new(Vec::new());
        thread::scope(|scope| {
            for i in 0..8 {
                let barrier = &barrier;
                let accepted = &accepted;
                scope.spawn(move || {
                    barrier.wait();
                    let _guard = lock(dir).unwrap();
                    let id = enqueue(dir, "main", &format!("message {i}"), None).unwrap();
                    accepted.lock().unwrap().push(id);
                });
            }
        });
        let _guard = lock(dir).unwrap();
        assert_eq!(
            list(dir).unwrap().iter().map(|p| p.id).collect::<Vec<_>>(),
            accepted.into_inner().unwrap()
        );
    }

    #[test]
    fn stable_submission_is_idempotent_even_after_claim() {
        let t = tempdir().unwrap();
        let dir = t.path();
        let _guard = lock(dir).unwrap();
        let id = Uuid::new_v4();
        assert_eq!(enqueue_id(dir, "main", "answer", None, id).unwrap(), id);
        assert_eq!(enqueue_id(dir, "main", "answer", None, id).unwrap(), id);
        claim(dir, id).unwrap();
        assert_eq!(enqueue_id(dir, "main", "answer", None, id).unwrap(), id);
        assert!(enqueue_id(dir, "main", "changed", None, id).is_err());
        assert_eq!(records(dir).unwrap().len(), 1);
        assert!(list(dir).unwrap().is_empty());
    }

    #[test]
    fn validates_input_and_bounds_multibyte_results() {
        let t = tempdir().unwrap();
        let dir = t.path();
        let _guard = lock(dir).unwrap();
        assert!(enqueue(dir, "../escape", "one", None).is_err());
        assert!(enqueue(dir, "main", "  ", None).is_err());
        assert!(enqueue(dir, "main", &"x".repeat(MAX_TEXT + 1), None).is_err());
        let id = enqueue(dir, "main", "one", None).unwrap();
        claim(dir, id).unwrap();
        assert!(finish(dir, id, "pending", None).is_err());
        finish(dir, id, "succeeded", Some(&"é".repeat(MAX_TEXT))).unwrap();
        let details = records(dir).unwrap().remove(0).details.unwrap();
        assert!(details.len() <= MAX_TEXT);
        assert!(details.ends_with("[Résultat tronqué]"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinks_and_uses_private_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let t = tempdir().unwrap();
        let other = tempdir().unwrap();
        let dir = t.path();
        symlink(other.path(), queue_dir(dir)).unwrap();
        assert!(lock(dir).is_err());
        assert!(list(dir).is_err());
        fs::remove_file(queue_dir(dir)).unwrap();
        let _guard = lock(dir).unwrap();
        let folder = queue_dir(dir);
        assert_eq!(
            folder.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
        let external = other.path().join("sqlite");
        fs::write(&external, "ne pas modifier").unwrap();
        let destination = folder.join(DB_NAME);
        symlink(&external, &destination).unwrap();
        assert!(enqueue(dir, "main", "one", None).is_err());
        assert_eq!(fs::read_to_string(&external).unwrap(), "ne pas modifier");
        fs::remove_file(&destination).unwrap();
        let id = enqueue(dir, "main", "one", None).unwrap();
        assert_eq!(
            destination.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(list(dir).unwrap()[0].id, id);
        let sidecar = folder.join(format!("{DB_NAME}-journal"));
        symlink(&external, sidecar).unwrap();
        assert!(list(dir).is_err());
        assert_eq!(fs::read_to_string(&external).unwrap(), "ne pas modifier");
    }
}
