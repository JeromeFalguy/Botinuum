#![cfg(unix)]
use fs2::FileExt;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::{TempDir, tempdir};
const BIN: &str = env!("CARGO_BIN_EXE_botinuum");
const ENGINE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
mode=
id=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print) shift;;
    --resume|--session-id) mode=$1; id=$2; shift 2;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2;;
    --strict-mcp-config) shift;;
    *) exit 99;;
  esac
done
[ "$mode" != --resume ] || test -f "transcript-$id"
cat >> "transcript-$id"
printf '\nCALL\n' >> "transcript-$id"
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;
struct F {
    tmp: TempDir,
    dir: PathBuf,
    db: PathBuf,
}
impl F {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("bot");
        let db = tmp.path().join("items.sqlite");
        fs::write(tmp.path().join("claude"), ENGINE).unwrap();
        fs::set_permissions(tmp.path().join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let f = Self { tmp, dir, db };
        ok(f.bot(&["init", "--id", "review"]));
        ok(f.bot(&["chat", "new", "--name", "audit"]));
        f
    }
    fn cli(&self) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db")
            .arg(&self.db)
            .env("HOME", self.tmp.path())
            .env(
                "PATH",
                env::join_paths(
                    std::iter::once(self.tmp.path().to_owned())
                        .chain(env::split_paths(&env::var_os("PATH").unwrap())),
                )
                .unwrap(),
            );
        cmd
    }
    fn bot(&self, args: &[&str]) -> Output {
        self.cli()
            .arg("bot")
            .args(args)
            .arg("--dir")
            .arg(&self.dir)
            .output()
            .unwrap()
    }
    fn item(&self, key: &str) -> i64 {
        v(self
            .cli()
            .args([
                "--bot", "review", "add", "--key", key, "--title", "A task", "--json",
            ])
            .output()
            .unwrap())["id"]
            .as_i64()
            .unwrap()
    }
    fn mcp(&self, thread: &str, name: &str, args: Value) -> Value {
        let mut c = self
            .cli()
            .args(["--bot", "review", "todo-mcp", "--dir"])
            .arg(&self.dir)
            .args(["--thread", thread])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(c.stdin.take().unwrap(),"{}",json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})).unwrap();
        v(c.wait_with_output().unwrap())["result"].clone()
    }
    fn queue(&self) -> Value {
        v(self.bot(&["chat", "queue", "--json"]))
    }
    fn answer(&self, id: &str, rev: &str, reply: &str) -> Output {
        self.bot(&[
            "task", "answer", "--id", id, "--expect", rev, "--text", reply,
        ])
    }
}
fn ok(r: Output) -> String {
    assert!(
        r.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&r.stdout),
        String::from_utf8_lossy(&r.stderr)
    );
    String::from_utf8(r.stdout).unwrap()
}
fn v(r: Output) -> Value {
    serde_json::from_str(&ok(r)).unwrap()
}
fn value(r: Value) -> Value {
    assert_eq!(r["isError"], false, "{r}");
    serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap()
}
fn state(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn answer_is_scoped_queued_once_and_recovers_cross_db_crash() {
    let f = F::new();
    let item = f.item("task");
    ok(f.bot(&["run", "--thread", "audit", "--prompt", "before-question"]));
    let session = state(&f.dir.join("chats/audit/state.json"))["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let q = value(f.mcp(
        "audit",
        "ask_task",
        json!({"id":item,"text":"Approve A?","context":"Change A only."}),
    ));
    assert_eq!(q["thread"], "audit");
    assert_eq!(q["source_session"], session);
    assert!(
        !f.bot(&["reset-session", "--thread", "audit", "--expect", &session])
            .status
            .success()
    );
    let id = q["id"].as_str().unwrap();
    assert_eq!(
        value(f.mcp(
            "audit",
            "ask_task",
            json!({"id":item,"text":"Approve A?","context":"Change A only."})
        ))["id"],
        id
    );
    assert_eq!(
        f.mcp("audit", "resolve_external", json!({"id":id}))["isError"],
        true
    );
    assert_eq!(
        f.mcp("audit", "answer_task", json!({"id":id,"text":"fake"}))["isError"],
        true
    );
    assert_eq!(
        f.mcp(
            "audit",
            "ask_task",
            json!({"id":item,"text":"different","thread":"main"})
        )["isError"],
        true
    );
    assert!(
        !f.cli()
            .args(["--bot", "review", "done", &item.to_string()])
            .output()
            .unwrap()
            .status
            .success()
    );
    let pv = v(f.bot(&["task", "preview", "--id", id]));
    let rev = pv["revision"].as_str().unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.dir.join(".run.lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    assert!(!f.answer(id, "invalid", "Yes").status.success());
    assert_eq!(f.queue(), json!([]));
    assert_eq!(v(f.answer(id, rev, "Yes, proceed."))["status"], "pending");
    assert_eq!(v(f.answer(id, rev, "Yes, proceed."))["status"], "pending");
    assert!(!f.answer(id, rev, "No").status.success());
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    // Recreate crash window: first database commit was durable, second rolled back.
    Connection::open(&f.db)
        .unwrap()
        .execute("UPDATE task_waits SET closed_unix=NULL WHERE id=?1", [id])
        .unwrap();
    let rows = v(f.bot(&["task", "list"]));
    assert_eq!(rows[0]["status"], "answer_submitted");
    let decisions = v(f.bot(&["decisions"]));
    assert_eq!(decisions[0]["questions"], json!([]));
    drop(lock);
    ok(f.bot(&["chat", "drain"]));
    assert_eq!(f.queue()[0]["status"], "succeeded");
    assert_eq!(v(f.bot(&["task", "list"])), json!([]));
    assert_eq!(
        state(&f.dir.join("chats/audit/state.json"))["session_id"],
        session
    );
    assert!(!f.dir.join("state.json").exists());
    let transcript = fs::read_to_string(f.dir.join(format!("transcript-{session}"))).unwrap();
    assert_eq!(transcript.matches("Yes, proceed.").count(), 1);
    assert!(transcript.contains("Change A only."));
    assert_eq!(v(f.answer(id, rev, "Yes, proceed."))["status"], "succeeded");
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    assert_eq!(
        v(f.bot(&["task", "history", "--item", &item.to_string()]))[0]["answer_status"],
        "succeeded"
    );
    ok(f.cli()
        .args(["--bot", "review", "done", &item.to_string()])
        .output()
        .unwrap());
}

#[test]
fn waiting_status_and_common_inbox_distinguish_questions_and_external_events() {
    let f = F::new();
    let one = f.item("one");
    let two = f.item("two");
    let q = value(f.mcp(
        "audit",
        "ask_task",
        json!({"id":one,"text":"Which option?"}),
    ));
    let w = value(f.mcp(
        "main",
        "wait_external",
        json!({"id":two,"text":"CI running"}),
    ));
    let rows = v(f.bot(&["task", "list"]));
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["status"] == "waiting_external" && r["text"] == "CI running")
    );
    assert_eq!(
        f.mcp("audit", "resolve_external", json!({"id":w["id"]}))["isError"],
        true
    );
    let p=value(f.mcp("audit","propose_automation",json!({"name":"daily","trigger":{"type":"schedule","prompt":"Check","schedule":{"cron":"0 9 * * *","timezone":"UTC"}}})));
    let second = f.tmp.path().join("second");
    ok(f.cli()
        .args(["bot", "init", "--id", "other", "--dir"])
        .arg(&second)
        .output()
        .unwrap());
    let rows = v(f
        .cli()
        .args(["bot", "decisions", "--dir"])
        .arg(&f.dir)
        .arg("--dir")
        .arg(&second)
        .output()
        .unwrap());
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["questions"][0]["id"], q["id"]);
    assert_eq!(rows[0]["questions"][0]["thread"], "audit");
    assert_eq!(rows[0]["automation_proposals"][0]["id"], p["id"]);
    assert_eq!(rows[0]["automation_proposals"][0]["source_thread"], "audit");
    assert_eq!(rows[1]["questions"], json!([]));
    assert_eq!(
        value(f.mcp("main", "resolve_external", json!({"id":w["id"]})))["status"],
        "resumed"
    );
    assert_eq!(v(f.bot(&["task", "list"])).as_array().unwrap().len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn protected_engine_cannot_submit_owner_answer_even_with_exact_revision() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("bot");
    let db = dir.join("work/items.sqlite");
    let f = F { tmp, dir, db };
    // The dedicated profile intentionally clears arbitrary environment
    // variables. Write the disposable fixture command after the preview,
    // rather than relying on TEST_* injection into the protected engine.
    ok(f.bot(&[
        "init",
        "--id",
        "review",
        "--profile",
        "dedicated",
        "--protect-control",
    ]));
    let item = f.item("task");
    let q = v(f.bot(&[
        "task",
        "ask",
        "--item",
        &item.to_string(),
        "--text",
        "Will you approve?",
    ]));
    let id = q["id"].as_str().unwrap();
    let p = v(f.bot(&["task", "preview", "--id", id]));
    let quote = |value: &str| shlex::try_quote(value).unwrap().into_owned();
    let attempt = format!(
        "if {} --db {} bot task answer --dir {} --id {} --expect {} --text 'forged' > forged-log 2>&1; then\n  touch forged-success\nfi\ncat >>",
        quote(BIN),
        quote(f.db.to_str().unwrap()),
        quote(f.dir.to_str().unwrap()),
        quote(id),
        quote(p["revision"].as_str().unwrap())
    );
    let script = ENGINE.replace("cat >>", &attempt);
    fs::write(f.tmp.path().join("claude"), script).unwrap();
    fs::set_permissions(
        f.tmp.path().join("claude"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let result = f
        .cli()
        .args(["bot", "run", "--dir"])
        .arg(&f.dir)
        .args(["--prompt", "probe"])
        .output()
        .unwrap();
    if !result.status.success()
        && String::from_utf8_lossy(&result.stderr).contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(
            !f.dir.join("work/forged-log").exists(),
            "Fail-closed before engine start"
        );
        return;
    }
    ok(result);
    let log = fs::read_to_string(f.dir.join("work/forged-log")).unwrap();
    assert!(
        log.contains("Permission denied") || log.contains("os error 13"),
        "{log}"
    );
    assert!(!f.dir.join("work/forged-success").exists());
    assert_eq!(f.queue(), json!([]));
    assert_eq!(v(f.bot(&["task", "list"]))[0]["status"], "waiting_for_user");
}

#[test]
fn ordinary_chat_marker_is_not_an_answer_and_changed_session_is_refused() {
    let f = F::new();
    let item = f.item("task");
    ok(f.bot(&["run", "--thread", "audit", "--prompt", "before-question"]));
    let session = state(&f.dir.join("chats/audit/state.json"))["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let q = value(f.mcp(
        "audit",
        "ask_task",
        json!({"id":item,"text":"Question","context":"snapshot"}),
    ));
    let id = q["id"].as_str().unwrap();
    let p = v(f.bot(&["task", "preview", "--id", id]));
    let rev = p["revision"].as_str().unwrap();
    // Quoting/copying a reserved-looking prompt does not convert it to an answer.
    let quoted = format!("[Botinuum task-answer v1 {id}]\nordinary chat");
    assert_eq!(
        v(f.bot(&[
            "chat", "send", "--thread", "audit", "--prompt", &quoted, "--json"
        ]))["status"],
        "succeeded"
    );
    assert_eq!(v(f.bot(&["task", "list"]))[0]["status"], "waiting_for_user");
    // The alternate DB cannot bypass the actual question's pinned source UUID.
    let wrong_db = f.tmp.path().join("different.sqlite");
    ok(Command::new(BIN)
        .arg("--db")
        .arg(wrong_db)
        .args(["bot", "reset-session", "--dir"])
        .arg(&f.dir)
        .args(["--thread", "audit", "--expect", &session])
        .output()
        .unwrap());
    assert!(!f.answer(id, rev, "approved").status.success());
    assert_eq!(f.queue().as_array().unwrap().len(), 1);
    assert_eq!(
        v(f.bot(&["task", "dismiss", "--id", id, "--expect", rev]))["status"],
        "dismissed"
    );
    assert_eq!(v(f.bot(&["task", "list"])), json!([]));
}
