use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::Serialize;
use std::{fs, path::Path, time::Duration};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Serialize)]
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
const SELECT: &str = "SELECT id,bot,item_key,title,url,priority,notes,revision,state,created,completed,brief FROM items";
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
    })
}

pub fn open(path: &Path) -> Result<Connection> {
    if path == Path::new(":memory:") {
        return Err("Indique un chemin pour une base persistante.".into());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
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
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS items(
            id INTEGER PRIMARY KEY, bot TEXT NOT NULL, item_key TEXT NOT NULL, title TEXT NOT NULL,
            url TEXT NOT NULL, priority INTEGER NOT NULL, notes TEXT NOT NULL, revision TEXT NOT NULL,
            state TEXT NOT NULL DEFAULT 'todo' CHECK(state IN ('todo','done')),
            created TEXT NOT NULL, completed TEXT, brief TEXT NOT NULL DEFAULT '', UNIQUE(bot,item_key)
        );
        CREATE TABLE IF NOT EXISTS item_highwater(
            singleton INTEGER PRIMARY KEY CHECK(singleton=1), last_deleted_id INTEGER NOT NULL
        );",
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
        "UPDATE items SET brief=? WHERE bot=? AND id=? AND state='todo'",
        params![brief, bot, id],
    )?;
    if n == 0 {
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
    let filter = "bot=? AND state='done' AND completed IS NOT NULL AND julianday(completed) <= ?";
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
