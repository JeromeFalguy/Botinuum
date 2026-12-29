#![cfg(unix)]
use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};
use uuid::Uuid;

const ENGINE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
id=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --session-id|--resume) id=$2; shift 2 ;;
    --print|--strict-mcp-config) shift ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    *) exit 99 ;;
  esac
done
cat >> observed
printf '\n' >> observed
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

struct Fixture {
    tmp: TempDir,
    a: PathBuf,
    b: PathBuf,
    da: PathBuf,
    db: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let a = tmp.path().join("alpha");
        let b = tmp.path().join("beta");
        let da = tmp.path().join("alpha.sqlite");
        let db = tmp.path().join("beta.sqlite");
        let engine = tmp.path().join("claude");
        fs::write(&engine, ENGINE).unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        let f = Self { tmp, a, b, da, db };
        ok(f.command(&f.da)
            .args(["bot", "init", "--id", "alpha", "--dir"])
            .arg(&f.a)
            .output()
            .unwrap());
        ok(f.command(&f.db)
            .args(["bot", "init", "--id", "beta", "--dir"])
            .arg(&f.b)
            .output()
            .unwrap());
        ok(f.command(&f.db)
            .args(["bot", "chat", "new", "--name", "review", "--dir"])
            .arg(&f.b)
            .output()
            .unwrap());
        f
    }
    fn command(&self, db: &Path) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.arg("--db").arg(db).env("HOME", self.tmp.path()).env(
            "PATH",
            env::join_paths(
                std::iter::once(self.tmp.path().to_owned())
                    .chain(env::split_paths(&env::var_os("PATH").unwrap())),
            )
            .unwrap(),
        );
        c
    }
    fn task(&self) -> i64 {
        let path = self.tmp.path().join("original.md");
        fs::write(&path, "source notes").unwrap();
        let out = ok(self
            .command(&self.da)
            .args([
                "--bot",
                "alpha",
                "add",
                "--key",
                "review-one",
                "--title",
                "Review this",
                "--notes-file",
            ])
            .arg(&path)
            .args(["--priority", "5", "--json"])
            .output()
            .unwrap());
        let id = out["id"].as_i64().unwrap();
        fs::write(&path, "source brief").unwrap();
        ok(self
            .command(&self.da)
            .args(["--bot", "alpha", "note", &id.to_string(), "--file"])
            .arg(&path)
            .arg("--json")
            .output()
            .unwrap());
        id
    }
    fn transfer(&self, action: &str, id: i64) -> Command {
        let mut c = self.command(&self.da);
        c.args(["bot", "transfer", action, "--dir"])
            .arg(&self.a)
            .arg("--to")
            .arg(&self.b)
            .arg("--destination-db")
            .arg(&self.db)
            .args(["--item", &id.to_string(), "--thread", "review"]);
        c
    }
    fn source(&self, id: i64) -> Value {
        ok(self
            .command(&self.da)
            .args(["--bot", "alpha", "show", &id.to_string(), "--json"])
            .output()
            .unwrap())
    }
    fn destinations(&self) -> Value {
        ok(self
            .command(&self.db)
            .args(["--bot", "beta", "list", "--state", "all", "--json"])
            .output()
            .unwrap())
    }
    fn queue(&self) -> Value {
        ok(self
            .command(&self.db)
            .args(["bot", "chat", "queue", "--json", "--dir"])
            .arg(&self.b)
            .output()
            .unwrap())
    }
    fn resume(&self, id: &str) -> Output {
        self.command(&self.da)
            .args(["bot", "transfer", "resume", "--dir"])
            .arg(&self.a)
            .args(["--id", id])
            .output()
            .unwrap()
    }
    fn prepared(&self, id: i64) -> (Uuid, Value, PathBuf) {
        let preview = ok(self.transfer("preview", id).output().unwrap());
        let tid = Uuid::new_v4();
        let folder = self.a.join("transfers");
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        let path = folder.join(format!("{tid}.json"));
        let intent = json!({"id":tid,"revision":preview["revision"],"payload":preview["transfer"],"phase":"prepared","destination_item":null});
        fs::write(&path, serde_json::to_vec(&intent).unwrap()).unwrap();
        (tid, intent, path)
    }
}
fn ok(o: Output) -> Value {
    assert!(
        o.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).unwrap_or(Value::Null)
}
fn err(o: Output, fragment: &str) {
    assert!(!o.status.success(), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(fragment),
        "{o:?}"
    );
}

#[test]
fn transfer_requires_unchanged_preview_preserves_item_and_wakes_exact_thread() {
    let f = Fixture::new();
    let id = f.task();
    let preview = ok(f.transfer("preview", id).output().unwrap());
    assert_eq!(preview["transfer"]["source_item"]["notes"], "source notes");
    assert_eq!(preview["transfer"]["source_item"]["brief"], "source brief");
    assert!(f.destinations().as_array().unwrap().is_empty());
    let note = f.tmp.path().join("revision");
    fs::write(&note, "updated brief").unwrap();
    ok(f.command(&f.da)
        .args(["--bot", "alpha", "note", &id.to_string(), "--file"])
        .arg(note)
        .arg("--json")
        .output()
        .unwrap());
    err(
        f.transfer("apply", id)
            .args(["--expect", preview["revision"].as_str().unwrap()])
            .output()
            .unwrap(),
        "périmé",
    );
    let handoff = f.tmp.path().join("handoff");
    fs::write(&handoff, "Continue with approved context").unwrap();
    let preview = ok(f
        .transfer("preview", id)
        .arg("--handoff-file")
        .arg(&handoff)
        .output()
        .unwrap());
    let accepted = ok(f
        .transfer("apply", id)
        .arg("--handoff-file")
        .arg(&handoff)
        .args(["--expect", preview["revision"].as_str().unwrap()])
        .output()
        .unwrap());
    assert_eq!(accepted["phase"], "accepted");
    assert_eq!(f.source(id)["state"], "done");
    assert_eq!(f.source(id)["transfer"]["completed"], true);
    err(
        f.command(&f.da)
            .args(["--bot", "alpha", "reopen", &id.to_string()])
            .output()
            .unwrap(),
        "transféré",
    );
    let tasks = f.destinations();
    assert_eq!(tasks.as_array().unwrap().len(), 1);
    assert_eq!(tasks[0]["priority"], 5);
    assert!(tasks[0]["notes"].as_str().unwrap().contains("source notes"));
    assert!(
        tasks[0]["notes"]
            .as_str()
            .unwrap()
            .contains("updated brief")
    );
    let queue = f.queue();
    assert_eq!(queue.as_array().unwrap().len(), 1);
    assert_eq!(queue[0]["id"], accepted["id"]);
    assert_eq!(queue[0]["thread"], "review");
    assert_eq!(queue[0]["status"], "succeeded");
    assert!(
        fs::read_to_string(f.b.join("observed"))
            .unwrap()
            .contains("Continue with approved context")
    );
    assert!(f.b.join("chats/review/state.json").exists());
    assert!(!f.b.join("state.json").exists());
    let before = fs::read(f.b.join("observed")).unwrap();
    ok(f.resume(accepted["id"].as_str().unwrap()));
    assert_eq!(f.queue(), queue);
    assert_eq!(fs::read(f.b.join("observed")).unwrap(), before);
}

#[test]
fn busy_target_and_crash_after_acceptance_are_idempotent() {
    let f = Fixture::new();
    let id = f.task();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.b.join(".run.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    let (tid, initial, path) = f.prepared(id);
    let accepted = ok(f.resume(&tid.to_string()));
    assert_eq!(accepted["phase"], "accepted");
    assert_eq!(f.queue()[0]["status"], "pending");
    assert!(!f.b.join("observed").exists());
    // Simulate process death after committing the receipt/queue, before the
    // accepted intent was atomically published.
    fs::write(path, serde_json::to_vec(&initial).unwrap()).unwrap();
    drop(lock);
    ok(f.resume(&tid.to_string()));
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    assert_eq!(f.queue()[0]["status"], "succeeded");
    assert_eq!(f.destinations().as_array().unwrap().len(), 1);
    assert_eq!(f.source(id)["transfer"]["completed"], true);
}

#[test]
fn reservation_survives_partial_failure_without_hiding_source_or_reusing_unrelated_item() {
    let f = Fixture::new();
    let id = f.task();
    let (tid, _, _) = f.prepared(id);
    let collision = format!("transfer-{tid}");
    let unrelated = ok(f
        .command(&f.db)
        .args([
            "--bot",
            "beta",
            "add",
            "--key",
            &collision,
            "--title",
            "unrelated",
            "--json",
        ])
        .output()
        .unwrap());
    err(f.resume(&tid.to_string()), "sans reçu");
    assert_eq!(f.source(id)["state"], "todo");
    assert_eq!(f.source(id)["transfer"]["completed"], false);
    assert!(f.queue().as_array().unwrap().is_empty());
    let path = f.tmp.path().join("note");
    fs::write(&path, "changed").unwrap();
    err(
        f.command(&f.da)
            .args(["--bot", "alpha", "note", &id.to_string(), "--file"])
            .arg(path)
            .output()
            .unwrap(),
        "transfert",
    );
    let db = rusqlite::Connection::open(&f.db).unwrap();
    db.execute(
        "DELETE FROM items WHERE id=?1",
        [unrelated["id"].as_i64().unwrap()],
    )
    .unwrap();
    ok(f.resume(&tid.to_string()));
    assert_eq!(f.source(id)["state"], "done");
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    assert_eq!(f.destinations()[0]["title"], "Review this");
}

#[test]
fn transfer_requires_resolved_question_and_preserves_task_specific_history() {
    let f = Fixture::new();
    let id = f.task();
    let question = ok(f
        .command(&f.da)
        .args(["bot", "task", "ask", "--dir"])
        .arg(&f.a)
        .args([
            "--item",
            &id.to_string(),
            "--text",
            "Which path?",
            "--context",
            "Task question context",
        ])
        .output()
        .unwrap());
    let question_id = question["id"].as_str().unwrap();
    err(
        f.transfer("preview", id).output().unwrap(),
        "attente active",
    );
    let preview = ok(f
        .command(&f.da)
        .args(["bot", "task", "preview", "--dir"])
        .arg(&f.a)
        .args(["--id", question_id])
        .output()
        .unwrap());
    ok(f.command(&f.da)
        .args(["bot", "task", "answer", "--dir"])
        .arg(&f.a)
        .args([
            "--id",
            question_id,
            "--expect",
            preview["revision"].as_str().unwrap(),
            "--text",
            "Use path B",
        ])
        .output()
        .unwrap());
    let preview = ok(f.transfer("preview", id).output().unwrap());
    assert!(
        preview["transfer"]["wait_history"][0]["answer_message"]["prompt"]
            .as_str()
            .unwrap()
            .contains("Use path B")
    );
    ok(f.transfer("apply", id)
        .args(["--expect", preview["revision"].as_str().unwrap()])
        .output()
        .unwrap());
    let target = f.destinations();
    let notes = target[0]["notes"].as_str().unwrap();
    assert!(notes.contains("Task question context") && notes.contains("Use path B"));
}

#[test]
fn transfer_refuses_worktree_association_created_after_preview() {
    let f = Fixture::new();
    let id = f.task();
    let preview = ok(f.transfer("preview", id).output().unwrap());
    let repo = f.tmp.path().join("project");
    fs::create_dir(&repo).unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    };
    git(&["init", "-q"]);
    fs::write(repo.join("readme"), "source").unwrap();
    git(&["add", "readme"]);
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "initial",
    ]);
    let config = f.a.join("bot.json");
    let mut content: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    content["worktreeRepositories"] = json!({"project":repo});
    fs::write(config, serde_json::to_vec(&content).unwrap()).unwrap();
    ok(f.command(&f.da)
        .args(["bot", "worktree", "prepare", "--dir"])
        .arg(&f.a)
        .args(["--item", &id.to_string(), "--repo", "project", "--json"])
        .output()
        .unwrap());
    err(
        f.transfer("apply", id)
            .args(["--expect", preview["revision"].as_str().unwrap()])
            .output()
            .unwrap(),
        "worktree associé",
    );
    assert_eq!(f.source(id)["state"], "todo");
    assert!(f.destinations().as_array().unwrap().is_empty());
}

#[test]
fn transfer_refuses_linked_destination_database_sidecar() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let id = f.task();
    // Initialize destination schema, then simulate a model-created sidecar
    // symlink in the writable workspace before the owner confirms transfer.
    let _ = f.destinations();
    let outside = f.tmp.path().join("outside");
    fs::write(&outside, "keep intact").unwrap();
    let journal = PathBuf::from(format!("{}-journal", f.db.display()));
    symlink(&outside, &journal).unwrap();
    let preview = ok(f.transfer("preview", id).output().unwrap());
    err(
        f.transfer("apply", id)
            .args(["--expect", preview["revision"].as_str().unwrap()])
            .output()
            .unwrap(),
        "non ordinaire",
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "keep intact");
    assert_eq!(f.source(id)["state"], "todo");
}

#[test]
fn partial_import_cannot_be_completed_pruned_or_transferred_before_source_finalizes() {
    let f = Fixture::new();
    let id = f.task();
    let preview = ok(f.transfer("preview", id).output().unwrap());
    // Real SQLite failure specifically after the destination import committed.
    let source_db = rusqlite::Connection::open(&f.da).unwrap();
    source_db.execute_batch("CREATE TRIGGER fail_completion BEFORE UPDATE OF state ON items WHEN NEW.state='done' BEGIN SELECT RAISE(FAIL,'fixture completion failed'); END;").unwrap();
    err(
        f.transfer("apply", id)
            .args(["--expect", preview["revision"].as_str().unwrap()])
            .output()
            .unwrap(),
        "fixture completion failed",
    );
    let target = f.destinations();
    let target_id = target[0]["id"].as_i64().unwrap();
    let tid = target[0]["incoming"]["transfer_id"].as_str().unwrap();
    assert_eq!(target[0]["incoming"]["ready"], false);
    assert_eq!(f.source(id)["transfer"]["completed"], false);
    err(
        f.command(&f.db)
            .args(["--bot", "beta", "done", &target_id.to_string()])
            .output()
            .unwrap(),
        "non finalisé",
    );
    let prune = ok(f
        .command(&f.db)
        .args(["--bot", "beta", "prune", "--days", "1", "--apply", "--json"])
        .output()
        .unwrap());
    assert_eq!(prune["deleted"], 0);
    assert_eq!(f.destinations()[0]["id"], target_id);
    assert!(f.queue().as_array().unwrap().is_empty());
    err(
        f.command(&f.db)
            .args(["bot", "task", "ask", "--dir"])
            .arg(&f.b)
            .args(["--item", &target_id.to_string(), "--text", "Don't ask yet"])
            .output()
            .unwrap(),
        "transfert",
    );
    err(
        f.command(&f.db)
            .args(["bot", "transfer", "preview", "--dir"])
            .arg(&f.b)
            .args(["--item", &target_id.to_string(), "--to"])
            .arg(&f.a)
            .arg("--destination-db")
            .arg(&f.da)
            .output()
            .unwrap(),
        "ouvert et non déjà transféré",
    );
    source_db
        .execute_batch("DROP TRIGGER fail_completion")
        .unwrap();
    let accepted = ok(f.resume(tid));
    assert_eq!(accepted["phase"], "accepted");
    assert_eq!(f.destinations()[0]["incoming"]["ready"], true);
    assert_eq!(f.destinations().as_array().unwrap().len(), 1);
    assert_eq!(f.source(id)["state"], "done");
    assert_eq!(f.queue()[0]["status"], "succeeded");
    ok(f.command(&f.db)
        .args(["--bot", "beta", "done", &target_id.to_string(), "--json"])
        .output()
        .unwrap());
}

#[test]
fn drainer_activates_incoming_receipt_after_queue_commit_crash() {
    let f = Fixture::new();
    let id = f.task();
    let (tid, initial, path) = f.prepared(id);
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.b.join(".run.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    let accepted = ok(f.resume(&tid.to_string()));
    let target_id = accepted["destination_item"].as_i64().unwrap();
    // Restore precisely the state after stable queue commit and before
    // activation with the recipient still busy.
    let db = rusqlite::Connection::open(&f.db).unwrap();
    db.execute(
        "UPDATE item_transfer_in SET ready=0 WHERE item_id=?1",
        [target_id],
    )
    .unwrap();
    fs::write(&path, serde_json::to_vec(&initial).unwrap()).unwrap();
    assert_eq!(f.destinations()[0]["incoming"]["ready"], false);
    drop(lock);
    ok(f.command(&f.db)
        .args(["bot", "chat", "drain", "--dir"])
        .arg(&f.b)
        .output()
        .unwrap());
    assert_eq!(f.destinations()[0]["incoming"]["ready"], true);
    assert_eq!(f.queue()[0]["status"], "succeeded");
    ok(f.resume(&tid.to_string()));
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    assert_eq!(f.destinations().as_array().unwrap().len(), 1);
}
