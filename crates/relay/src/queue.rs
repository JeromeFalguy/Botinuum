use crate::{Result, unix_time, webhook::Config};
use fs2::FileExt;
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const MAX_PENDING: i64 = 1000;
const MAX_ATTEMPTS: u32 = 5;

pub enum Enqueue {
    New,
    Duplicate,
    Full,
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let c = Connection::open(path)?;
    c.busy_timeout(Duration::from_secs(2))?;
    Ok(c)
}

pub fn init(path: &Path) -> Result<()> {
    fs::create_dir_all(path.parent().ok_or("Spool sans dossier parent.")?)?;
    connect(path)?.execute_batch(
        "CREATE TABLE IF NOT EXISTS queue(
            event_id TEXT PRIMARY KEY, route TEXT NOT NULL, data TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
            due INTEGER NOT NULL DEFAULT 0, queued INTEGER NOT NULL
            DEFAULT (CAST(strftime('%s','now') AS INTEGER))
        );
        CREATE INDEX IF NOT EXISTS queue_due ON queue(status, due, queued);",
    )?;
    Ok(())
}

pub fn enqueue(path: &Path, route: &str, key: &str, data: &Value) -> Result<Enqueue> {
    let mut c = connect(path)?;
    let t = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let exists: bool = t.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue WHERE event_id=?1)",
        [key],
        |r| r.get(0),
    )?;
    if exists {
        return Ok(Enqueue::Duplicate);
    }
    let pending: i64 = t.query_row(
        "SELECT count(*) FROM queue WHERE status='pending'",
        [],
        |r| r.get(0),
    )?;
    if pending >= MAX_PENDING {
        return Ok(Enqueue::Full);
    }
    t.execute(
        "INSERT INTO queue(event_id,route,data) VALUES(?1,?2,?3)",
        params![key, route, serde_json::to_string(data)?],
    )?;
    t.commit()?;
    Ok(Enqueue::New)
}

pub fn status(path: &Path) -> Result<BTreeMap<String, u64>> {
    let c = connect(path)?;
    let mut stmt = c.prepare("SELECT status,count(*) FROM queue GROUP BY status")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

struct Event {
    id: String,
    route: String,
    data: String,
    attempts: u32,
}

pub fn drain(config: &Config) -> Result<Option<Value>> {
    let path = &config.spool;
    let mut lock_path = path.as_os_str().to_os_string();
    lock_path.push(".worker.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    match FileExt::try_lock_exclusive(&lock) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let c = connect(path)?;
    let mut stmt = c.prepare(
        "SELECT event_id,route,data,attempts FROM queue WHERE status='pending' AND due <= ?1
         ORDER BY due,queued,event_id LIMIT 1",
    )?;
    let mut rows = stmt.query([unix_time()])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let event = Event {
        id: row.get(0)?,
        route: row.get(1)?,
        data: row.get(2)?,
        attempts: row.get(3)?,
    };
    // Release the SELECT before invoking the bot; webhook ingestion continues during the wake.
    drop(rows);
    drop(stmt);
    let okay = wake(config, &event).unwrap_or(false);
    let attempts = event.attempts + 1;
    let status = if okay {
        "done"
    } else if attempts >= MAX_ATTEMPTS {
        "failed"
    } else {
        "pending"
    };
    c.execute(
        "UPDATE queue SET status=?1, attempts=?2, due=?3 WHERE event_id=?4",
        params![
            status,
            attempts,
            unix_time() + 30 * (1_u64 << (attempts - 1)),
            event.id
        ],
    )?;
    Ok(Some(
        json!({"route":event.route,"event_id":event.id,"status":status,"attempts":attempts}),
    ))
}

fn wake(config: &Config, event: &Event) -> Result<bool> {
    let route = config.routes.get(&event.route).ok_or("Route supprimée.")?;
    let mut payload = tempfile::NamedTempFile::new_in(
        config.spool.parent().ok_or("Spool sans dossier parent.")?,
    )?;
    payload.write_all(event.data.as_bytes())?;
    payload.flush()?;
    let mut cmd = Command::new(&config.botinuum);
    if let Some(db) = &route.bot_db {
        cmd.arg("--db").arg(db);
    }
    cmd.args(["bot", "wake", "--dir"])
        .arg(&route.bot_dir)
        .args([
            "--trigger",
            &route.trigger,
            "--event-id",
            &event.id,
            "--event-data",
        ])
        .arg(payload.path())
        .arg("--json")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for name in config.secret_envs() {
        cmd.env_remove(name);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            if let Ok(pid) = i32::try_from(child.id()) {
                // SAFETY: this command was started in its own process group, with child PID as PGID.
                unsafe {
                    libc::killpg(pid, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn legacy_queue_is_preserved_and_failed_wakes_have_bounded_retries() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool");
        let binary = dir.path().join("fail");
        fs::write(&binary, "#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let conf = dir.path().join("config.json");
        fs::write(
            &conf,
            json!({
            "spool":spool, "botinuum":binary, "routes":{
                "g":{"provider":"github","instance":"https://github.com","repository":"a/b",
                    "actions":["opened"],"auth":"github-hmac","secretEnv":"SECRET",
                    "trigger":"review","botDir":dir.path()}
            }})
            .to_string(),
        )
        .unwrap();
        let config = Config::load(&conf, false).unwrap();
        connect(&spool).unwrap().execute_batch(
            "CREATE TABLE queue(event_id TEXT PRIMARY KEY, route TEXT NOT NULL, data TEXT NOT NULL,
             status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
             due INTEGER NOT NULL DEFAULT 0, queued INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)));
             INSERT INTO queue(event_id,route,data,status) VALUES('finished','g','{}','done');
             INSERT INTO queue(event_id,route,data) VALUES('to-retry','g','{}');",
        ).unwrap();
        init(&spool).unwrap();
        assert!(matches!(
            enqueue(&spool, "g", "finished", &json!({})).unwrap(),
            Enqueue::Duplicate
        ));
        for n in 1..=MAX_ATTEMPTS {
            let item = drain(&config).unwrap().unwrap();
            assert_eq!(item["attempts"], n);
            assert!(drain(&config).unwrap().is_none());
            connect(&spool)
                .unwrap()
                .execute("UPDATE queue SET due=0 WHERE event_id='to-retry'", [])
                .unwrap();
        }
        assert!(drain(&config).unwrap().is_none());
        assert_eq!(
            status(&spool).unwrap(),
            BTreeMap::from([("done".into(), 1), ("failed".into(), 1)])
        );
    }
}
