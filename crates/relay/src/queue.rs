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
const DEFER_SECONDS: u64 = 30;
// Busy/paused reports are small JSON objects. Ignore oversized or non-JSON
// stdout from older installations or custom launchers.
const MAX_REPORT_BYTES: usize = 8192;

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

enum WakeOutcome {
    Completed,
    Deferred(&'static str),
    Failed,
}

/// The wake binary is the trusted source of machine status; do not infer a
/// pause from stderr, response text or the incoming event payload.
fn failure_report(bytes: &[u8]) -> WakeOutcome {
    if bytes.len() > MAX_REPORT_BYTES {
        return WakeOutcome::Failed;
    }
    match serde_json::from_slice::<Value>(bytes)
        .ok()
        .and_then(|report| report["status"].as_str().map(str::to_owned))
        .as_deref()
    {
        Some("busy") => WakeOutcome::Deferred("busy"),
        Some("paused") => WakeOutcome::Deferred("paused"),
        _ => WakeOutcome::Failed,
    }
}

// Read at most this many chunks per iteration, even if a hostile child
// continuously fills stdout, so the existing wake deadline is always checked.
const DRAIN_CHUNKS: usize = 16;
const DRAIN_CHUNK_BYTES: usize = 8192;

struct ReportCapture {
    reader: std::process::ChildStdout,
    bytes: Vec<u8>,
    invalid: bool,
}

impl ReportCapture {
    fn new(reader: std::process::ChildStdout) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: reader owns a live pipe descriptor; the read end alone
            // is made nonblocking, so the child's stdout semantics stay intact.
            let flags = unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_GETFL) };
            if flags == -1
                || unsafe {
                    libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
                } == -1
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        // Unix supports nonblocking read; native Windows uses PeekNamedPipe
        // to bound each read by the bytes currently present in the pipe.
        Ok(Self {
            reader,
            bytes: Vec::new(),
            invalid: false,
        })
    }

    #[cfg(unix)]
    fn read_available(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::io::Read;
        self.reader.read(buf)
    }

    #[cfg(windows)]
    fn read_available(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::{ffi::c_void, io::Read, os::windows::io::AsRawHandle, ptr};
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn PeekNamedPipe(
                pipe: *mut c_void,
                buffer: *mut c_void,
                buffer_size: u32,
                bytes_read: *mut u32,
                available: *mut u32,
                bytes_left: *mut u32,
            ) -> i32;
        }
        let mut available = 0;
        // SAFETY: ChildStdout owns a live anonymous read pipe which can be
        // peeked, exactly one reader is used, all optional outputs are null.
        let ok = unsafe {
            PeekNamedPipe(
                self.reader.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                &mut available,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            // ERROR_BROKEN_PIPE: normal closure by the writer.
            if error.raw_os_error() == Some(109) {
                return Ok(0);
            }
            return Err(error);
        }
        if available == 0 {
            return Err(std::io::Error::from(ErrorKind::WouldBlock));
        }
        let cap = buf.len().min(available as usize);
        // Single reader: peeked bytes cannot be consumed elsewhere.
        self.reader.read(&mut buf[..cap])
    }

    fn drain(&mut self) {
        let mut buf = [0; DRAIN_CHUNK_BYTES];
        for _ in 0..DRAIN_CHUNKS {
            match self.read_available(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    // Retain at most one byte beyond the limit as a truncation
                    // marker, then keep reading and discarding excess output.
                    let keep = n.min((MAX_REPORT_BYTES + 1).saturating_sub(self.bytes.len()));
                    self.bytes.extend_from_slice(&buf[..keep]);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.invalid = true;
                    break;
                }
            }
        }
    }

    fn failure(&self) -> WakeOutcome {
        if self.invalid {
            WakeOutcome::Failed
        } else {
            failure_report(&self.bytes)
        }
    }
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
    let outcome = wake(config, &event).unwrap_or(WakeOutcome::Failed);
    let (status, attempts, delay, deferred) = match outcome {
        WakeOutcome::Deferred(reason) => ("pending", event.attempts, DEFER_SECONDS, Some(reason)),
        WakeOutcome::Completed | WakeOutcome::Failed => {
            let attempts = event.attempts + 1;
            let status = match outcome {
                WakeOutcome::Completed => "done",
                _ if attempts >= MAX_ATTEMPTS => "failed",
                _ => "pending",
            };
            (status, attempts, 30 * (1_u64 << (attempts - 1)), None)
        }
    };
    c.execute(
        "UPDATE queue SET status=?1, attempts=?2, due=?3 WHERE event_id=?4",
        params![status, attempts, unix_time() + delay, event.id],
    )?;
    let mut report =
        json!({"route":event.route,"event_id":event.id,"status":status,"attempts":attempts});
    if let Some(reason) = deferred {
        report["deferred"] = json!(reason);
    }
    Ok(Some(report))
}

fn wake(config: &Config, event: &Event) -> Result<WakeOutcome> {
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
        .stdout(Stdio::piped())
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
    let mut stdout = match child.stdout.take().map(ReportCapture::new) {
        Some(Ok(capture)) => capture,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(WakeOutcome::Failed);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        stdout.drain();
        if let Some(status) = child.try_wait()? {
            // Drain currently available bytes once more, but never wait for
            // EOF: a descendant may keep the inherited stdout handle open.
            stdout.drain();
            return Ok(if status.success() {
                WakeOutcome::Completed
            } else {
                stdout.failure()
            });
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
            return Ok(WakeOutcome::Failed);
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

    #[test]
    fn busy_and_paused_events_remain_pending_without_spending_retries() {
        let dir = tempfile::tempdir().unwrap();
        let spool = dir.path().join("spool");
        let binary = dir.path().join("wake");
        // Changing the mode is equivalent to pausing/resuming the bot. Only
        // the successful mode represents a launch of the actual engine.
        fs::write(
            &binary,
            r#"#!/bin/sh
case "$(cat "$0.mode")" in
 busy) printf '%s\n' '{"status":"busy"}'; exit 1 ;;
 paused) printf '%s\n' '{"status":"paused"}'; exit 1 ;;
 fail) printf '%s\n' '{"status":"failed","response":"paused"}'; exit 1 ;;
 resume) printf 'launched\n' >> "$0.launches"; printf '%s\n' '{"status":"succeeded"}'; exit 0 ;;
esac
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        let mode = binary.with_extension("mode");
        let launches = binary.with_extension("launches");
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
        init(&spool).unwrap();
        let incoming = json!({"status":"paused", "number":7});
        enqueue(&spool, "g", "evt", &incoming).unwrap();
        let force_due = || {
            connect(&spool)
                .unwrap()
                .execute("UPDATE queue SET due=0 WHERE event_id='evt'", [])
                .unwrap();
        };
        let drain_due = || {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(report) = drain(&config).unwrap() {
                    break report;
                }
                assert!(Instant::now() < deadline, "eligible event was not drained");
                thread::sleep(Duration::from_millis(5));
            }
        };
        fs::write(&mode, "fail").unwrap();
        let failed = drain_due();
        assert_eq!(failed["attempts"], 1);
        assert!(failed.get("deferred").is_none());
        for reason in ["busy", "paused", "busy", "paused", "busy", "paused"] {
            force_due();
            fs::write(&mode, reason).unwrap();
            let before = unix_time();
            let deferred = drain_due();
            assert_eq!(deferred["attempts"], 1);
            assert_eq!(deferred["status"], "pending");
            assert_eq!(deferred["deferred"], reason);
            assert!(drain(&config).unwrap().is_none());
            let (due, data): (u64, String) = connect(&spool)
                .unwrap()
                .query_row(
                    "SELECT due,data FROM queue WHERE event_id='evt'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(due >= before + DEFER_SECONDS);
            assert_eq!(serde_json::from_str::<Value>(&data).unwrap(), incoming);
            assert!(!launches.exists());
        }
        force_due();
        fs::write(&mode, "resume").unwrap();
        let resumed = drain_due();
        assert_eq!(resumed["status"], "done");
        assert_eq!(resumed["attempts"], 2);
        assert!(resumed.get("deferred").is_none());
        assert_eq!(fs::read_to_string(&launches).unwrap(), "launched\n");
        assert!(matches!(
            enqueue(&spool, "g", "evt", &incoming).unwrap(),
            Enqueue::Duplicate
        ));
        force_due();
        assert!(drain(&config).unwrap().is_none());
        assert_eq!(
            status(&spool).unwrap(),
            BTreeMap::from([("done".into(), 1)])
        );
    }

    #[test]
    fn failure_report_requires_bounded_top_level_status() {
        for (report, reason) in [
            (r#"{"status":"busy"}"#.to_owned(), Some("busy")),
            (r#"{"status":"paused"}"#.to_owned(), Some("paused")),
            (r#"{"response":{"status":"paused"}}"#.to_owned(), None),
            (r#"{"status":"failed","response":"busy"}"#.to_owned(), None),
            (r#"{"status":"paused"} garbage"#.to_owned(), None),
            (
                format!("{{\"status\":\"busy\"}}{}", " ".repeat(MAX_REPORT_BYTES)),
                None,
            ),
        ] {
            let actual = match failure_report(report.as_bytes()) {
                WakeOutcome::Deferred(reason) => Some(reason),
                WakeOutcome::Failed => None,
                WakeOutcome::Completed => panic!("a failure report cannot imply success"),
            };
            assert_eq!(actual, reason);
        }
    }

    #[test]
    fn captures_oversized_stdout_without_unbounded_storage() {
        let mut child = Command::new("sh")
            .args([
                "-c",
                "printf '{\"status\":\"busy\"}'; head -c 2097152 /dev/zero; exit 1",
            ])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut capture = ReportCapture::new(child.stdout.take().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            capture.drain();
            if child.try_wait().unwrap().is_some() {
                capture.drain();
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("oversized stdout blocked the wake binary");
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(capture.bytes.len(), MAX_REPORT_BYTES + 1);
        assert!(matches!(capture.failure(), WakeOutcome::Failed));
    }

    #[test]
    fn child_exit_with_descendant_stdout_open_does_not_wait_for_eof() {
        use std::os::unix::process::CommandExt;
        let mut child = Command::new("sh")
            .args([
                "-c",
                "(sleep 5) & printf '%s\\n' '{\"status\":\"paused\"}'; exit 1",
            ])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let group = i32::try_from(child.id()).unwrap();
        let mut capture = ReportCapture::new(child.stdout.take().unwrap()).unwrap();
        let start = Instant::now();
        loop {
            capture.drain();
            if child.try_wait().unwrap().is_some() {
                capture.drain();
                break;
            }
            if start.elapsed() >= Duration::from_secs(2) {
                // SAFETY: our child was created in its own group.
                unsafe {
                    libc::killpg(group, libc::SIGKILL);
                }
                let _ = child.wait();
                panic!("wake child did not exit promptly");
            }
            thread::sleep(Duration::from_millis(5));
        }
        // Clean up the test descendant, even though its inherited stdout did
        // not block the collector. No production child is left behind by test.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(matches!(capture.failure(), WakeOutcome::Deferred("paused")));
    }
}
