#![cfg(unix)]
use fs2::FileExt;
use rusqlite::Connection;
use serde_json::Value;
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
mode=
id=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print|--strict-mcp-config) shift ;;
    --resume|--session-id) mode=$1; id=$2; shift 2 ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    *) exit 99 ;;
  esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
[ "$mode" != --resume ] || test -f "transcript-$id"
message=$(cat)
printf '%s\n' "$message" >> "transcript-$id"
printf '%s\n' "$id" >> calls
case "$message" in *'"owner_message":"fail"'*) exit 7;; esac
printf '{"type":"result","is_error":false,"session_id":"%s","result":"reply-%s"}\n' "$id" "$(basename "$PWD")"
"#;

struct Fixture {
    root: TempDir,
    roster: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let engine = root.path().join("claude");
        fs::write(&engine, ENGINE).unwrap();
        fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
        let roster = root.path().join("roster.json");
        let f = Self { root, roster };
        for id in ["alpha", "beta", "uninvited"] {
            f.bot(id, id);
        }
        f
    }
    fn cmd(&self) -> Command {
        let path = env::join_paths(
            std::iter::once(self.root.path().to_owned())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.env("PATH", path)
            .env("HOME", self.root.path())
            .env("CLAUDE_CONFIG_DIR", self.root.path().join(".claude"))
            .arg("--db")
            .arg(self.root.path().join("todo.sqlite"));
        c
    }
    fn path(&self, label: &str) -> PathBuf {
        self.root.path().join(label)
    }
    fn bot(&self, id: &str, folder: &str) {
        let dir = self.path(folder);
        ok(self
            .cmd()
            .args(["bot", "init", "--id", id, "--dir"])
            .arg(&dir)
            .output()
            .unwrap());
        ok(self
            .cmd()
            .args(["bot", "roster", "--file"])
            .arg(&self.roster)
            .args(["add", "--dir"])
            .arg(dir)
            .output()
            .unwrap());
    }
    fn group(&self, action: &str, args: &[&str]) -> Output {
        self.cmd()
            .args(["bot", "group", action, "--file"])
            .arg(&self.roster)
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    }
    fn create(&self) -> Value {
        value(self.group(
            "create",
            &["--id", "review", "--member", "beta", "--member", "alpha"],
        ))
    }
    fn send(&self, req: Uuid, prompt: &str, names: &[&str]) -> Output {
        let req = req.to_string();
        let mut args = vec![
            "--id",
            "review",
            "--request-id",
            req.as_str(),
            "--prompt",
            prompt,
        ];
        for name in names {
            args.extend(["--recipient", name]);
        }
        self.group("send", &args)
    }
    fn retry(&self, req: Uuid) -> Value {
        value(self.group(
            "retry",
            &["--id", "review", "--request-id", &req.to_string()],
        ))
    }
    fn history(&self) -> Value {
        value(self.group("history", &["--id", "review"]))
    }
    fn calls(&self, bot: &str) -> Vec<String> {
        fs::read_to_string(self.path(bot).join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    fn state(&self, bot: &str, thread: &str) -> Value {
        let path = if thread == "main" {
            self.path(bot).join("state.json")
        } else {
            self.path(bot).join("chats").join(thread).join("state.json")
        };
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
    fn busy(&self, bot: &str) -> fs::File {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.path(bot).join(".run.lock"))
            .unwrap();
        FileExt::lock_exclusive(&lock).unwrap();
        lock
    }
    fn queue(&self, bot: &str) -> Value {
        value(
            self.cmd()
                .args(["bot", "chat", "queue", "--dir"])
                .arg(self.path(bot))
                .arg("--json")
                .output()
                .unwrap(),
        )
    }
}
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn value(out: Output) -> Value {
    serde_json::from_str(&ok(out)).unwrap()
}
fn remove_roster(f: &Fixture, bot: &str) {
    ok(f.cmd()
        .args(["bot", "roster", "--file"])
        .arg(&f.roster)
        .args(["remove", "--bot", bot])
        .output()
        .unwrap());
}
fn session_id(state: &Value) -> &str {
    state["session_id"].as_str().unwrap()
}

#[test]
fn group_attribution_isolated_threads_public_context_and_idempotent_turns() {
    let f = Fixture::new();
    ok(f.cmd()
        .args(["bot", "run", "--dir"])
        .arg(f.path("beta"))
        .args(["--prompt", "PRIVATE-MAIN-MARKER"])
        .output()
        .unwrap());
    let beta_private = f.state("beta", "main");
    let group = f.create();
    assert_eq!(group["members"][0]["bot"], "alpha");
    let thread = group["members"][0]["thread"].as_str().unwrap();
    // Namespace cannot be created as an unrelated ordinary thread.
    assert!(
        !f.cmd()
            .args(["bot", "chat", "new", "--dir"])
            .arg(f.path("alpha"))
            .args(["--name", thread])
            .output()
            .unwrap()
            .status
            .success()
    );
    let req = Uuid::new_v4();
    let first = value(f.send(req, "Analyse publique", &["beta", "alpha"]));
    assert_eq!(first["id"], req.to_string());
    assert_eq!(first["recipients"][0]["details"], "reply-alpha");
    assert_eq!(first["recipients"][1]["details"], "reply-beta");
    assert_eq!(first["recipients"][0]["status"], "succeeded");
    assert_eq!(first["recipients"][1]["status"], "succeeded");
    let a = f.state("alpha", thread);
    let b = f.state("beta", thread);
    assert_ne!(session_id(&a), session_id(&b));
    assert_ne!(session_id(&beta_private), session_id(&b));
    assert_eq!(f.state("beta", "main"), beta_private);
    assert_eq!(
        value(f.send(req, "Analyse publique", &["alpha", "beta"])),
        first
    );
    assert_eq!(f.retry(req), first);
    assert!(
        !f.send(req, "Autre contenu", &["alpha", "beta"])
            .status
            .success()
    );
    assert!(
        !f.send(Uuid::new_v4(), "No", &["uninvited"])
            .status
            .success()
    );
    assert_eq!(f.calls("alpha").len(), 1);
    assert_eq!(f.calls("beta").len(), 2);
    assert!(f.calls("uninvited").is_empty());
    let second = value(f.send(Uuid::new_v4(), "Suite", &["alpha"]));
    assert_eq!(second["recipients"].as_array().unwrap().len(), 1);
    assert_eq!(f.state("alpha", thread), a);
    assert_eq!(f.calls("beta").len(), 2);
    let transcript = fs::read_to_string(
        f.path("alpha")
            .join(format!("transcript-{}", session_id(&a))),
    )
    .unwrap();
    assert!(transcript.contains("reply-beta"));
    assert!(!transcript.contains("PRIVATE-MAIN-MARKER"));
    let history = f.history();
    assert_eq!(history["total_turns"], 2);
    assert_eq!(history["turns"][0], first);
    assert_eq!(history["turns"][1], second);
    assert_eq!(f.calls("alpha").len(), 2); // history is not a wake
    let list = value(f.group("list", &[]));
    assert_eq!(list[0], group);
    let org = value(
        f.cmd()
            .args(["bot", "roster", "--file"])
            .arg(&f.roster)
            .arg("list")
            .output()
            .unwrap(),
    );
    assert!(org["groups"]["review"].is_object());
}

#[test]
fn busy_recipient_and_interrupted_admission_reconcile_without_replaying() {
    let f = Fixture::new();
    f.create();
    let lock = f.busy("alpha");
    let req = Uuid::new_v4();
    let first = value(f.send(req, "travail", &["alpha", "beta"]));
    assert_eq!(first["recipients"][0]["status"], "queued");
    assert_eq!(first["recipients"][1]["status"], "succeeded");
    let queue_id = first["recipients"][0]["id"].clone();
    assert!(f.calls("alpha").is_empty());
    assert_eq!(f.calls("beta").len(), 1);
    // Emulate process death at the boundary immediately after stable queue
    // admission but before the corresponding group-journal status update.
    {
        let db = Connection::open(f.path("roster.json.groups/groups.sqlite")).unwrap();
        let raw: String = db
            .query_row("SELECT data FROM turns", [], |r| r.get(0))
            .unwrap();
        let mut turn: Value = serde_json::from_str(&raw).unwrap();
        turn["recipients"][0]["admitted"] = false.into();
        turn["recipients"][0]["status"] = "waiting".into();
        db.execute(
            "UPDATE turns SET data=?1",
            [serde_json::to_string(&turn).unwrap()],
        )
        .unwrap();
    }
    let queued = f.retry(req);
    assert_eq!(queued["recipients"][0]["id"], queue_id);
    assert_eq!(queued["recipients"][0]["status"], "queued");
    assert_eq!(f.queue("alpha").as_array().unwrap().len(), 1);
    drop(lock);
    let done = f.retry(req);
    assert_eq!(done["recipients"][0]["id"], queue_id);
    assert_eq!(done["recipients"][0]["status"], "succeeded");
    assert_eq!(f.queue("alpha").as_array().unwrap().len(), 1);
    assert_eq!(f.calls("alpha").len(), 1);
    assert_eq!(f.calls("beta").len(), 1);
    assert_eq!(f.retry(req), done);
}

#[test]
fn failed_and_unknown_claims_are_never_replayed_by_group_retry() {
    let f = Fixture::new();
    f.create();
    let failed = Uuid::new_v4();
    let result = value(f.send(failed, "fail", &["alpha"]));
    assert_eq!(result["recipients"][0]["status"], "failed");
    let calls = f.calls("alpha").len();
    assert_eq!(f.retry(failed), result);
    assert_eq!(f.calls("alpha").len(), calls);
    let lock = f.busy("beta");
    let req = Uuid::new_v4();
    let queued = value(f.send(req, "recover", &["beta"]));
    assert_eq!(queued["recipients"][0]["status"], "queued");
    // Simulate ordinary queue crash with a committed claim and unknown outcome.
    let db = Connection::open(f.path("beta/chat-queue/items.sqlite")).unwrap();
    db.execute(
        "UPDATE messages SET status='running' WHERE id=?1",
        [queued["recipients"][0]["id"].as_str().unwrap()],
    )
    .unwrap();
    drop(db);
    drop(lock);
    assert_eq!(f.retry(req)["recipients"][0]["status"], "running");
    assert!(f.calls("beta").is_empty());
    assert_eq!(f.queue("beta").as_array().unwrap().len(), 1);
}

#[test]
fn roster_replacement_never_reroutes_existing_group_messages() {
    let f = Fixture::new();
    f.create();
    let lock = f.busy("alpha");
    let req = Uuid::new_v4();
    assert_eq!(
        value(f.send(req, "initial", &["alpha"]))["recipients"][0]["status"],
        "queued"
    );
    remove_roster(&f, "alpha");
    f.bot("alpha", "replacement");
    let result = f.retry(req);
    assert_eq!(result["recipients"][0]["status"], "unavailable");
    assert!(
        !f.send(Uuid::new_v4(), "don't reroute", &["alpha"])
            .status
            .success()
    );
    assert!(f.calls("replacement").is_empty());
    assert!(!Path::new(&f.path("replacement/chat-queue/items.sqlite")).exists());
    drop(lock);
}

#[test]
fn group_history_pages_and_old_turns_are_recoverable() {
    let f = Fixture::new();
    f.create();
    let lock = f.busy("alpha");
    let mut ids = Vec::new();
    for i in 0..21 {
        let req = Uuid::new_v4();
        ids.push(req);
        assert_eq!(
            value(f.send(req, &format!("message {i}"), &["alpha"]))["recipients"][0]["status"],
            "queued"
        );
    }
    let latest = f.history();
    assert_eq!(latest["total_turns"], 21);
    assert_eq!(latest["turns"].as_array().unwrap().len(), 20);
    assert_eq!(latest["next_before"], ids[1].to_string());
    let older = value(f.group(
        "history",
        &[
            "--id",
            "review",
            "--before",
            latest["next_before"].as_str().unwrap(),
        ],
    ));
    assert_eq!(older["turns"].as_array().unwrap().len(), 1);
    assert_eq!(older["turns"][0]["id"], ids[0].to_string());
    assert_eq!(older["next_before"], Value::Null);
    let first = value(f.group(
        "show",
        &["--id", "review", "--request-id", &ids[0].to_string()],
    ));
    assert_eq!(first, older["turns"][0]);
    assert!(f.calls("alpha").is_empty());
    drop(lock);
}
