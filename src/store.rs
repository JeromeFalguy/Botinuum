use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub id: i64,
    pub bot: String,
    pub item_key: String,
    pub title: String,
    pub url: String,
    pub priority: i64,
    pub notes: String,
    pub revision: String,
    pub state: String,
    pub created: String,
    pub completed: Option<String>,
    pub brief: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransferMarker>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting: Option<WaitSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming: Option<IncomingTransfer>,
}

impl Item {
    pub fn incoming_pending(&self) -> bool {
        self.incoming.as_ref().is_some_and(|receipt| !receipt.ready)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingTransfer {
    pub transfer_id: String,
    pub ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitSummary {
    pub id: String,
    pub thread: String,
    pub kind: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferMarker {
    pub transfer_id: String,
    pub destination: String,
    pub completed: bool,
}
#[derive(Serialize)]
pub struct Added {
    pub id: i64,
    pub created: bool,
}
#[derive(Serialize)]
pub struct Change<'a> {
    pub id: i64,
    pub state: &'a str,
}
#[derive(Serialize)]
pub struct Pruned {
    pub eligible: usize,
    pub deleted: usize,
    pub ids: Vec<i64>,
    pub dry_run: bool,
}
pub struct NewItem<'a> {
    pub key: &'a str,
    pub title: &'a str,
    pub url: &'a str,
    pub priority: i64,
    pub notes: &'a str,
}
const SELECT: &str =
    "SELECT id,bot,item_key,title,url,priority,notes,revision,state,created,completed,brief,
    (SELECT transfer_id FROM item_transfer_out WHERE item_id=items.id),
    (SELECT destination FROM item_transfer_out WHERE item_id=items.id),
    (SELECT completed FROM item_transfer_out WHERE item_id=items.id),
    (SELECT task_waits.id FROM task_waits WHERE task_waits.bot=items.bot AND item_id=items.id AND closed_unix IS NULL),
    (SELECT thread FROM task_waits WHERE task_waits.bot=items.bot AND item_id=items.id AND closed_unix IS NULL),
    (SELECT kind FROM task_waits WHERE task_waits.bot=items.bot AND item_id=items.id AND closed_unix IS NULL),
    (SELECT text FROM task_waits WHERE task_waits.bot=items.bot AND item_id=items.id AND closed_unix IS NULL),
    (SELECT transfer_id FROM item_transfer_in WHERE item_id=items.id),
    (SELECT ready FROM item_transfer_in WHERE item_id=items.id) FROM items";
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%S+00:00','now')";

fn row(r: &Row<'_>) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
        bot: r.get(1)?,
        item_key: r.get(2)?,
        title: r.get(3)?,
        url: r.get(4)?,
        priority: r.get(5)?,
        notes: r.get(6)?,
        revision: r.get(7)?,
        state: r.get(8)?,
        created: r.get(9)?,
        completed: r.get(10)?,
        brief: r.get(11)?,
        transfer: match r.get::<_, Option<String>>(12)? {
            Some(transfer_id) => Some(TransferMarker {
                transfer_id,
                destination: r.get(13)?,
                completed: r.get(14)?,
            }),
            None => None,
        },
        waiting: match r.get::<_, Option<String>>(15)? {
            Some(id) => Some(WaitSummary {
                id,
                thread: r.get(16)?,
                kind: r.get(17)?,
                reason: r.get(18)?,
            }),
            None => None,
        },
        incoming: match r.get::<_, Option<String>>(19)? {
            Some(transfer_id) => Some(IncomingTransfer {
                transfer_id,
                ready: r.get(20)?,
            }),
            None => None,
        },
    })
}

pub fn open(path: &Path) -> Result<Connection> {
    open_inner(path, false)
}

/// The new owner-side task actions may run while the model has write access
/// to work/. Refuse symlink/hardlink substitutions before opening that DB
/// with the owner's permissions; SQLite also checks its filename itself.
pub fn open_checked(path: &Path) -> Result<Connection> {
    open_inner(path, true)
}

fn assert_db_files(path: &Path) -> Result<()> {
    for p in std::iter::once(path.to_owned()).chain(["-journal", "-wal", "-shm"].map(|suffix| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        std::path::PathBuf::from(name)
    })) {
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if m.nlink() != 1 {
                        return Err("Lien physique interdit pour la base d’une tâche.".into());
                    }
                }
            }
            Ok(_) => return Err("Fichier de base ou journal de tâche non ordinaire.".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn open_inner(path: &Path, checked: bool) -> Result<Connection> {
    if path == Path::new(":memory:") {
        return Err("Indique un chemin pour une base persistante.".into());
    }
    if checked {
        // Check existing ancestors *before* mkdir; a pre-existing symlink
        // must never cause owner-side creation of unrelated directories.
        for parent in std::path::absolute(path)?.ancestors().skip(1) {
            match fs::symlink_metadata(parent) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err("Dossier de base de tâche non ordinaire.".into()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        assert_db_files(path)?;
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    if checked {
        assert_db_files(path)?;
        let absolute = std::path::absolute(path)?;
        for parent in absolute.ancestors().skip(1) {
            if !fs::symlink_metadata(parent)?.is_dir() {
                return Err("Dossier de base de tâche non ordinaire.".into());
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Don't change permissions of existing user files.
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(file) => {
                file.sync_all()?;
                if let Some(parent) = path.parent() {
                    fs::File::open(if parent.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        parent
                    })?
                    .sync_all()?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let db = if checked {
        assert_db_files(path)?;
        Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?
    } else {
        Connection::open(path)?
    };
    db.busy_timeout(Duration::from_secs(5))?;
    if checked {
        db.execute_batch("PRAGMA synchronous=FULL;")?;
    }
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS items(
            id INTEGER PRIMARY KEY, bot TEXT NOT NULL, item_key TEXT NOT NULL, title TEXT NOT NULL,
            url TEXT NOT NULL, priority INTEGER NOT NULL, notes TEXT NOT NULL, revision TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'todo' CHECK(state IN ('todo','done')),
            created TEXT NOT NULL, completed TEXT, brief TEXT NOT NULL DEFAULT '', UNIQUE(bot,item_key)
        );
        CREATE TABLE IF NOT EXISTS item_highwater(
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), last_deleted_id INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS item_transfer_out(
            item_id INTEGER PRIMARY KEY, transfer_id TEXT NOT NULL UNIQUE,
            destination TEXT NOT NULL, completed INTEGER NOT NULL CHECK(completed IN (0,1))
        );
        CREATE TABLE IF NOT EXISTS item_transfer_in(
            transfer_id TEXT PRIMARY KEY, item_id INTEGER NOT NULL UNIQUE,
            bot TEXT NOT NULL, imported_key TEXT NOT NULL,
            ready INTEGER NOT NULL DEFAULT 0 CHECK(ready IN (0,1))
        );
        CREATE TABLE IF NOT EXISTS task_waits(
            id TEXT PRIMARY KEY NOT NULL, bot TEXT NOT NULL, item_id INTEGER NOT NULL,
            thread TEXT NOT NULL, source_session TEXT, kind TEXT NOT NULL CHECK(kind IN ('question','external')),
            text TEXT NOT NULL, context TEXT NOT NULL, created_unix INTEGER NOT NULL,
            closed_unix INTEGER
        );
        CREATE UNIQUE INDEX IF NOT EXISTS task_wait_active ON task_waits(bot,item_id) WHERE closed_unix IS NULL;",
    )?;
    Ok(db)
}

pub fn list(db: &Connection, bot: &str, state: Option<&str>) -> Result<Vec<Item>> {
    let mut q = db.prepare(&format!(
        "{SELECT} WHERE bot=?1 AND (?2 IS NULL OR state=?2) ORDER BY state DESC,priority DESC,id"
    ))?;
    Ok(q.query_map(params![bot, state], row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn list_limited(
    db: &Connection,
    bot: &str,
    state: Option<&str>,
    limit: u32,
) -> Result<Vec<Item>> {
    let mut q = db.prepare(&format!(
        "{SELECT} WHERE bot=?1 AND (?2 IS NULL OR state=?2) ORDER BY state DESC,priority DESC,id LIMIT ?3"
    ))?;
    Ok(q.query_map(params![bot, state, limit], row)?
        .collect::<rusqlite::Result<_>>()?)
}

/// Read-only, minimal projection for owner roster search. Never creates or
/// migrates a SQLite database while looking for items.
pub fn search_titles(
    path: &Path,
    bot: &str,
    needle_lower: &str,
    number: Option<i64>,
    limit: usize,
) -> Result<Vec<(i64, String, String)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let path = std::path::absolute(path)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    for parent in path.ancestors().skip(1) {
        if !fs::symlink_metadata(parent)?.is_dir() {
            return Err("Dossier de base de tâche non ordinaire.".into());
        }
    }
    assert_db_files(&path)?;
    let db = Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(5))?;
    let exists: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='items' AND type='table')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    let mut statement = db.prepare(
        "SELECT id,substr(title,1,240),substr(state,1,16) FROM items WHERE bot=? ORDER BY id",
    )?;
    let mut rows = statement.query([bot])?;
    let mut results = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let title: String = row.get(1)?;
        if number == Some(id) || title.to_lowercase().contains(needle_lower) {
            results.push((id, title, row.get(2)?));
            if results.len() == limit {
                break;
            }
        }
    }
    Ok(results)
}

pub fn get(db: &Connection, bot: &str, id: i64) -> Result<Item> {
    db.query_row(
        &format!("{SELECT} WHERE bot=? AND id=?"),
        params![bot, id],
        row,
    )
    .optional()?
    .ok_or_else(|| "Item inconnu pour ce bot.".into())
}

pub fn add(db: &mut Connection, bot: &str, item: NewItem<'_>) -> Result<Added> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = tx.execute(
        &format!(
            "INSERT INTO items(id,bot,item_key,title,url,priority,notes,revision,created)
         VALUES(MAX((SELECT COALESCE(MAX(id),0) FROM items),
                    COALESCE((SELECT last_deleted_id FROM item_highwater WHERE singleton=1),0))+1,
                ?,?,?,?,?,?,'',{NOW}) ON CONFLICT(bot,item_key) DO NOTHING"
        ),
        params![
            bot,
            item.key,
            item.title,
            item.url,
            item.priority,
            item.notes
        ],
    )? == 1;
    let id = tx.query_row(
        "SELECT id FROM items WHERE bot=? AND item_key=?",
        params![bot, item.key],
        |r| r.get(0),
    )?;
    tx.commit()?;
    Ok(Added { id, created })
}

pub fn note<'a>(db: &Connection, bot: &str, id: i64, brief: &str) -> Result<Change<'a>> {
    let n = db.execute(
        "UPDATE items SET brief=? WHERE bot=? AND id=? AND state='todo'
            AND NOT EXISTS(SELECT 1 FROM item_transfer_out WHERE item_id=items.id)
            AND NOT EXISTS(SELECT 1 FROM item_transfer_in WHERE item_id=items.id AND ready=0)",
        params![brief, bot, id],
    )?;
    if n == 0 {
        if get(db, bot, id).is_ok_and(|item| item.transfer.is_some() || item.incoming_pending()) {
            return Err(
                "Item en cours de transfert ou transféré ; consulte bot transfer list.".into(),
            );
        }
        return Err("Item introuvable ou terminé ; rouvre-le d’abord.".into());
    }
    Ok(Change { id, state: "todo" })
}

pub fn transition<'a>(
    db: &mut Connection,
    bot: &str,
    id: i64,
    state: &'a str,
) -> Result<Change<'a>> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = get(&tx, bot, id)?;
    if item.incoming_pending() {
        return Err("Transfert entrant non finalisé ; attends son acceptation durable.".into());
    }
    if item.transfer.is_some() && state != item.state {
        return Err("Item en cours de transfert ou transféré ; consulte bot transfer list.".into());
    }
    if state == "done" && active_wait(&tx, bot, id)?.is_some() {
        return Err("Cette tâche attend une réponse ou un événement ; traite son attente avant de la terminer.".into());
    }
    if item.state != state {
        tx.execute(&format!(
            "UPDATE items SET state=?1, completed=CASE WHEN ?1='done' THEN {NOW} ELSE NULL END WHERE bot=?2 AND id=?3"),
            params![state,bot,id])?;
    }
    tx.commit()?;
    Ok(Change { id, state })
}

pub fn prune(db: &mut Connection, bot: &str, days: u32, apply: bool) -> Result<Pruned> {
    if apply {
        db.pragma_update(None, "secure_delete", true)?;
    }
    let tx = db.transaction_with_behavior(if apply {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let cutoff: f64 = tx.query_row(
        "SELECT julianday('now', ?)",
        [format!("-{days} days")],
        |r| r.get(0),
    )?;
    let filter = "bot=? AND state='done' AND completed IS NOT NULL AND julianday(completed) <= ?
        AND NOT EXISTS(SELECT 1 FROM item_transfer_in WHERE item_id=items.id AND ready=0)";
    let ids: Vec<i64> = {
        let mut q = tx.prepare(&format!("SELECT id FROM items WHERE {filter} ORDER BY id"))?;
        q.query_map(params![bot, cutoff], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?
    };
    let mut deleted = 0;
    if let (true, Some(&last_id)) = (apply, ids.last()) {
        tx.execute("INSERT INTO item_highwater(singleton,last_deleted_id) VALUES(1,?)
           ON CONFLICT(singleton) DO UPDATE SET last_deleted_id=MAX(last_deleted_id,excluded.last_deleted_id)",
           [last_id])?;
        tx.execute("DELETE FROM task_waits WHERE bot=?1 AND item_id IN (SELECT id FROM items WHERE bot=?1 AND state='done' AND completed IS NOT NULL AND julianday(completed) <= ?2 AND NOT EXISTS(SELECT 1 FROM item_transfer_in WHERE item_id=items.id AND ready=0))", params![bot, cutoff])?;
        deleted = tx.execute(
            &format!("DELETE FROM items WHERE {filter}"),
            params![bot, cutoff],
        )?;
    }
    tx.commit()?;
    Ok(Pruned {
        eligible: ids.len(),
        deleted,
        ids,
        dry_run: !apply,
    })
}

/// Reserve an unchanged source task before publishing anything at the
/// destination. Until completion, expose the marker and refuse normal edits.
pub fn reserve_transfer(
    db: &mut Connection,
    original: &Item,
    transfer_id: &str,
    destination: &str,
) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let completed: Option<bool> = tx.query_row(
        "SELECT completed FROM item_transfer_out WHERE item_id=?1 AND transfer_id=?2 AND destination=?3",
        params![original.id,transfer_id,destination], |r| r.get(0),
    ).optional()?;
    if completed == Some(true) {
        return Ok(()); // the owner may already have pruned the completed item
    }
    let current = get(&tx, &original.bot, original.id)?;
    if let Some(marker) = &current.transfer {
        if marker.transfer_id != transfer_id || marker.destination != destination {
            return Err("Une autre réattribution existe déjà pour cet item.".into());
        }
        if marker.completed {
            return Ok(());
        }
    }
    let mut unmarked = current.clone();
    unmarked.transfer = None;
    if &unmarked != original || current.state != "todo" || current.incoming_pending() {
        return Err("L’item source a changé depuis l’aperçu ; transfert refusé.".into());
    }
    if active_wait(&tx, &original.bot, original.id)?.is_some() {
        return Err("L’item source a une attente active ; transfert refusé.".into());
    }
    if current.transfer.is_none() {
        tx.execute("INSERT INTO item_transfer_out(item_id,transfer_id,destination,completed) VALUES(?1,?2,?3,0)", params![original.id,transfer_id,destination])?;
    }
    tx.commit()?;
    Ok(())
}

/// The destination receipt and its new item are committed together. An
/// unrelated existing key never counts as receipt for this transfer.
pub fn import_transfer(
    db: &mut Connection,
    bot: &str,
    transfer_id: &str,
    source: &Item,
    notes: &str,
) -> Result<i64> {
    let key = format!("transfer-{transfer_id}");
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(i64, String, String, bool)> = tx
        .query_row(
            "SELECT item_id,bot,imported_key,ready FROM item_transfer_in WHERE transfer_id=?1",
            [transfer_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((id, old_bot, old_key, ready)) = existing {
        if old_bot != bot || old_key != key {
            return Err("Reçu de transfert incohérent.".into());
        }
        // A pending receipt must still have its untouched, non-actionable
        // item. Once ready, normal item retention may prune it, but the
        // completed receipt remains durable and must not recreate it.
        if !ready {
            let item = get(&tx, bot, id)?;
            if item.state != "todo" || !item.incoming_pending() {
                return Err("Item entrant en attente incohérent.".into());
            }
        }
        return Ok(id);
    }
    let created = tx.execute(
        &format!(
            "INSERT INTO items(id,bot,item_key,title,url,priority,notes,revision,created,brief)
         VALUES(MAX((SELECT COALESCE(MAX(id),0) FROM items),
                    COALESCE((SELECT last_deleted_id FROM item_highwater WHERE singleton=1),0))+1,
                ?1,?2,?3,?4,?5,?6,?7,{NOW},?8) ON CONFLICT(bot,item_key) DO NOTHING"
        ),
        params![
            bot,
            key,
            source.title,
            source.url,
            source.priority,
            notes,
            source.revision,
            source.brief
        ],
    )?;
    if created != 1 {
        return Err("La clé réservée au transfert existe sans reçu ; rien n’a été importé.".into());
    }
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO item_transfer_in(transfer_id,item_id,bot,imported_key) VALUES(?1,?2,?3,?4)",
        params![transfer_id, id, bot, key],
    )?;
    tx.commit()?;
    Ok(id)
}

/// Make the destination task actionable only after its stable owner queue
/// entry has been committed. A drainer can reconcile this transaction after
/// a crash between those two stores, before any model sees the transfer wake.
pub fn activate_transfer(db: &mut Connection, bot: &str, transfer_id: &str) -> Result<i64> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, ready): (i64, bool) = tx
        .query_row(
            "SELECT item_id,ready FROM item_transfer_in WHERE transfer_id=?1 AND bot=?2",
            params![transfer_id, bot],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or("Reçu de transfert entrant absent.")?;
    if !ready {
        let item = get(&tx, bot, id)?;
        if item.state != "todo" || !item.incoming_pending() {
            return Err("Item entrant en attente incohérent.".into());
        }
        tx.execute(
            "UPDATE item_transfer_in SET ready=1 WHERE transfer_id=?1 AND bot=?2",
            params![transfer_id, bot],
        )?;
    }
    tx.commit()?;
    Ok(id)
}

pub fn complete_transfer(db: &mut Connection, bot: &str, id: i64, transfer_id: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let completed: Option<bool> = tx
        .query_row(
            "SELECT completed FROM item_transfer_out WHERE item_id=?1 AND transfer_id=?2",
            params![id, transfer_id],
            |r| r.get(0),
        )
        .optional()?;
    if completed == Some(true) {
        return Ok(());
    }
    let current = get(&tx, bot, id)?;
    let marker = current
        .transfer
        .ok_or("Réservation de transfert absente.")?;
    if marker.transfer_id != transfer_id {
        return Err("Réservation de transfert incohérente.".into());
    }
    if !marker.completed {
        tx.execute(
            &format!("UPDATE items SET state='done', completed={NOW} WHERE bot=?1 AND id=?2"),
            params![bot, id],
        )?;
        tx.execute(
            "UPDATE item_transfer_out SET completed=1 WHERE item_id=?1 AND transfer_id=?2",
            params![id, transfer_id],
        )?;
    }
    tx.commit()?;
    Ok(())
}
#[derive(Clone, Debug, Serialize)]
pub struct TaskWait {
    pub id: String,
    pub bot: String,
    pub item_id: i64,
    pub thread: String,
    pub source_session: Option<String>,
    pub kind: String,
    pub text: String,
    pub context: String,
    pub created_unix: u64,
    pub closed_unix: Option<u64>,
}
const WAIT_SELECT: &str = "SELECT id,bot,item_id,thread,source_session,kind,text,context,created_unix,closed_unix FROM task_waits";
fn wait_row(r: &Row<'_>) -> rusqlite::Result<TaskWait> {
    Ok(TaskWait {
        id: r.get(0)?,
        bot: r.get(1)?,
        item_id: r.get(2)?,
        thread: r.get(3)?,
        source_session: r.get(4)?,
        kind: r.get(5)?,
        text: r.get(6)?,
        context: r.get(7)?,
        created_unix: r.get(8)?,
        closed_unix: r.get(9)?,
    })
}
pub fn active_wait(db: &Connection, bot: &str, id: i64) -> Result<Option<TaskWait>> {
    Ok(db
        .query_row(
            &format!("{WAIT_SELECT} WHERE bot=?1 AND item_id=?2 AND closed_unix IS NULL"),
            params![bot, id],
            wait_row,
        )
        .optional()?)
}
pub fn wait_history(db: &Connection, bot: &str, id: i64) -> Result<Vec<TaskWait>> {
    let mut stmt = db.prepare(&format!(
        "{WAIT_SELECT} WHERE bot=?1 AND item_id=?2 ORDER BY created_unix,rowid"
    ))?;
    Ok(stmt
        .query_map(params![bot, id], wait_row)?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn waits(db: &Connection, bot: &str) -> Result<Vec<TaskWait>> {
    let mut stmt = db.prepare(&format!(
        "{WAIT_SELECT} WHERE bot=?1 AND closed_unix IS NULL ORDER BY created_unix,rowid"
    ))?;
    Ok(stmt
        .query_map([bot], wait_row)?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn get_wait(db: &Connection, bot: &str, id: &str) -> Result<TaskWait> {
    db.query_row(
        &format!("{WAIT_SELECT} WHERE bot=?1 AND id=?2"),
        params![bot, id],
        wait_row,
    )
    .optional()?
    .ok_or_else(|| "Attente inconnue pour ce bot.".into())
}
#[allow(clippy::too_many_arguments)]
pub fn create_wait(
    db: &mut Connection,
    bot: &str,
    item_id: i64,
    thread: &str,
    source_session: Option<Uuid>,
    kind: &str,
    text: &str,
    context: &str,
) -> Result<TaskWait> {
    if !matches!(kind, "question" | "external")
        || !crate::valid_bot_name(thread)
        || text.trim().is_empty()
        || text.len() > 8192
        || context.len() > 32768
        || crate::visible(text) != text
        || serde_json::to_string(&serde_json::json!({"question":text,"context":context}))?.len()
            > 48 * 1024
        || crate::visible(context) != context
    {
        return Err("Attente invalide (question/motif non vide, 8 Kio max, contexte 32 Kio max, caractères visibles).".into());
    }
    let source_session = source_session.map(|id| id.to_string());
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let item = get(&tx, bot, item_id)?;
    if item.transfer.is_some() || item.incoming_pending() {
        return Err("Item en cours de transfert ou transféré.".into());
    }
    if item.state != "todo" {
        return Err("Tâche terminée.".into());
    }
    if let Some(wait) = active_wait(&tx, bot, item_id)? {
        if wait.thread == thread
            && wait.source_session == source_session
            && wait.kind == kind
            && wait.text == text
            && wait.context == context
        {
            return Ok(wait);
        }
        return Err("Une attente existe déjà pour cette tâche ; résous-la d'abord.".into());
    }
    let id = Uuid::new_v4().to_string();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    tx.execute("INSERT INTO task_waits(id,bot,item_id,thread,source_session,kind,text,context,created_unix) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![id,bot,item_id,thread,source_session,kind,text,context,now])?;
    let row = get_wait(&tx, bot, &id)?;
    tx.commit()?;
    Ok(row)
}
pub fn close_wait(db: &Connection, bot: &str, id: &str) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    if db.execute(
        "UPDATE task_waits SET closed_unix=COALESCE(closed_unix,?3) WHERE bot=?1 AND id=?2",
        params![bot, id, now],
    )? != 1
    {
        return Err("Attente inconnue pour ce bot.".into());
    }
    Ok(())
}
