use rusqlite::{Connection, params};
use serde_json::Value;
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static RUN: AtomicU64 = AtomicU64::new(0);

struct Sandbox {
    root: PathBuf,
    db: PathBuf,
}
impl Sandbox {
    fn new() -> Self {
        let root = env::temp_dir().join(format!(
            "botinuum-test-{}-{}",
            std::process::id(),
            RUN.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let db = root.join("test data.sqlite");
        Self { root, db }
    }

    fn program(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.arg("--db").arg(&self.db).env("BOTINUUM_BOT", "reader");
        c
    }

    fn cmd(&self, args: &[&str]) -> Output {
        self.program().args(args).output().unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        let o = self.cmd(&args);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    }

    fn add(&self, key: &str) -> i64 {
        self.json(&["add", "--key", key, "--title", key])["id"]
            .as_i64()
            .unwrap()
    }

    fn old(&self, id: i64, col: &str) {
        let db = Connection::open(&self.db).unwrap();
        db.execute(
            &format!("UPDATE items SET {col}=strftime('%Y-%m-%dT%H:%M:%S+00:00','now','-45 days') WHERE id=?"),
            [id],
        )
        .unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn scoped_and_idempotent() {
    let dir = Sandbox::new();
    let a = dir.add("same");
    assert_eq!(
        dir.json(&["add", "--key", "same", "--title", "ignored"]),
        serde_json::json!({"id": a, "created": false})
    );
    let b = dir.json(&[
        "--bot",
        "other",
        "add",
        "--key",
        "same",
        "--title",
        "different",
    ]);
    assert_ne!(b["id"], a);
    let list = dir.json(&["list"]);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], a);
    assert_eq!(
        dir.cmd(&["--bot", "other", "done", &a.to_string()])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn notes_and_state_roundtrip() {
    let dir = Sandbox::new();
    let id = dir.add("item").to_string();
    let path = dir.root.join("note.md");
    fs::write(&path, "À vérifier.").unwrap();
    let note = ["brief", &id, "--file", path.to_str().unwrap()];
    assert_eq!(dir.json(&note)["state"], "todo");
    assert_eq!(dir.json(&["show", &id])["brief"], "À vérifier.");
    assert_eq!(dir.json(&["done", &id])["state"], "done");
    let completed = dir.json(&["show", &id])["completed"].clone();
    assert!(completed.is_string());
    dir.json(&["done", &id]);
    assert_eq!(dir.json(&["show", &id])["completed"], completed);
    assert_eq!(dir.cmd(&note).status.code(), Some(1));
    assert_eq!(dir.json(&["reopen", &id])["state"], "todo");
    assert!(dir.json(&["show", &id])["completed"].is_null());
}

#[test]
fn retention_only_old_done_of_selected_bot_and_no_id_reuse() {
    let dir = Sandbox::new();
    let active = dir.add("ancien mais actif");
    let recent = dir.add("fini récemment");
    let reopened = dir.add("rouvert");
    let other = dir.json(&[
        "--bot", "other", "add", "--key", "other", "--title", "other",
    ])["id"]
        .as_i64()
        .unwrap();
    let expired = dir.add("ancien terminé");
    for id in [recent, reopened, expired] {
        dir.json(&["done", &id.to_string()]);
    }
    dir.json(&["--bot", "other", "done", &other.to_string()]);
    dir.old(active, "created");
    dir.old(recent, "created");
    for id in [reopened, other, expired] {
        dir.old(id, "completed");
    }
    dir.json(&["reopen", &reopened.to_string()]);
    dir.json(&["done", &reopened.to_string()]);
    assert_eq!(
        dir.json(&["prune", "--days", "30"]),
        serde_json::json!({"eligible":1,"deleted":0,"ids":[expired],"dry_run":true})
    );
    assert_eq!(
        dir.json(&["list", "--state", "all"])
            .as_array()
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        dir.json(&["prune", "--days", "30", "--apply"]),
        serde_json::json!({"eligible":1,"deleted":1,"ids":[expired],"dry_run":false})
    );
    assert_eq!(
        dir.json(&["list", "--state", "all"])
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        dir.json(&["--bot", "other", "list", "--state", "done"])[0]["id"],
        other
    );
    assert!(dir.add("new") > expired);
}

#[test]
fn reads_preexisting_database() {
    let dir = Sandbox::new();
    let old = Connection::open(&dir.db).unwrap();
    old.execute_batch("CREATE TABLE items(
               id INTEGER PRIMARY KEY, bot TEXT NOT NULL, item_key TEXT NOT NULL, title TEXT NOT NULL,
               url TEXT NOT NULL, priority INTEGER NOT NULL, notes TEXT NOT NULL, revision TEXT NOT NULL,
               state TEXT NOT NULL DEFAULT 'todo' CHECK(state IN ('todo','done')),
               created TEXT NOT NULL, completed TEXT, brief TEXT NOT NULL DEFAULT '', UNIQUE(bot,item_key));
               INSERT INTO items VALUES(4,'demo','initial','Item existant','',10,'notes','abc',
                'done','2021-01-01T00:00:00+00:00','2021-01-02T00:00:00+00:00','note existante');").unwrap();
    let v = dir.json(&["--bot", "demo", "show", "4"]);
    assert_eq!(v["revision"], "abc");
    assert_eq!(v["brief"], "note existante");
    assert_eq!(
        dir.json(&["--bot", "demo", "prune", "--days", "30"])["ids"][0],
        4
    );
    let n: i64 = old
        .query_row(
            "SELECT COUNT(*) FROM items WHERE bot=?",
            params!["demo"],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn scoped_context_does_not_read_or_create_database() {
    let dir = Sandbox::new();
    let o = dir.cmd(&["--bot", "my-bot", "context"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let body = String::from_utf8(o.stdout).unwrap();
    assert!(body.contains("--bot my-bot list --json"));
    assert!(body.contains(dir.db.to_str().unwrap()));
    assert!(!dir.db.exists());
    dir.add("not-for-the-context");
    assert!(
        !String::from_utf8(dir.cmd(&["context"]).stdout)
            .unwrap()
            .contains("not-for-the-context")
    );
}

#[test]
fn concurrent_retry_creates_one_item() {
    let dir = Sandbox::new();
    let jobs: Vec<_> = (0..8)
        .map(|_| {
            dir.program()
                .args(["add", "--key", "same", "--title", "same", "--json"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut created = 0;
    for job in jobs {
        let o = job.wait_with_output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let result: Value = serde_json::from_slice(&o.stdout).unwrap();
        created += usize::from(result["created"].as_bool().unwrap());
        assert_eq!(result["id"], 1);
    }
    assert_eq!(created, 1);
}

#[test]
fn invalid_retention_and_external_integration_absent() {
    let dir = Sandbox::new();
    for args in [
        &["prune", "--days", "0"][..],
        &["prune", "--apply"][..],
        &["gitlab-prepare"][..],
    ] {
        assert_eq!(dir.cmd(args).status.code(), Some(2));
    }
    assert!(!dir.db.exists());
}
