#![cfg(unix)]
use fs2::FileExt;
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

const ENGINE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
mode=
id=
print=no
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print) print=yes; shift ;;
    --resume|--session-id) mode=$1; id=$2; shift 2 ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    --strict-mcp-config) shift ;;
    *) exit 99 ;;
  esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
[ "$mode" != --resume ] || test -f "transcript-$id"
if [ "$print" = no ]; then
  printf '%s\n' interactive >> "transcript-$id"
  [ ! -f hold-native ] || { touch native-ready; while [ -e hold-native ]; do sleep 0.05; done; }
  exit
fi
message=$(cat)
printf '%s\n' "$message" >> "transcript-$id"
printf '%s\n' "$message" >> observed-order
if [ "$message" = "slow" ]; then
  touch slow-ready
  while [ -e hold-slow ]; do sleep 0.05; done
fi
[ "$message" != "fail" ] || exit 5
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

struct Fixture {
    tmp: TempDir,
    bot: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let bot = tmp.path().join("bot");
        fs::write(tmp.path().join("claude"), ENGINE).unwrap();
        fs::set_permissions(tmp.path().join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let fixture = Self { tmp, bot };
        ok(fixture.cmd(&["init", "--id", "sample"]).output().unwrap());
        fixture
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        let path = env::join_paths(
            std::iter::once(self.tmp.path().to_owned())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        c.env("PATH", path)
            .env("HOME", self.tmp.path())
            .env("CLAUDE_CONFIG_DIR", self.tmp.path().join(".claude"))
            .arg("--db")
            .arg(self.tmp.path().join("items.sqlite"))
            .arg("bot")
            .args(args)
            .arg("--dir")
            .arg(&self.bot);
        c
    }
    fn chat(&self, args: &[&str]) -> Command {
        let mut all = vec!["chat"];
        all.extend(args);
        self.cmd(&all)
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&ok(self.chat(args).output().unwrap())).unwrap()
    }
    fn state(&self, name: &str) -> Value {
        let path = if name == "main" {
            self.bot.join("state.json")
        } else {
            self.bot.join("chats").join(name).join("state.json")
        };
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    }
    fn wait_file(&self, name: &str) {
        let start = Instant::now();
        while !self.bot.join(name).exists() {
            assert!(start.elapsed() < Duration::from_secs(8), "missing {name}");
            thread::sleep(Duration::from_millis(20));
        }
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

fn error(out: Output, msg: &str) {
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(msg),
        "{out:?}"
    );
}

#[test]
fn threads_preserve_independent_sessions_shared_workspace_and_archival() {
    let f = Fixture::new();
    ok(f.cmd(&["run", "--prompt", "first"]).output().unwrap());
    let first = f.state("main");
    ok(f.chat(&["new", "--name", "review"]).output().unwrap());
    ok(f.chat(&["open", "--thread", "review"]).output().unwrap());
    let second = f.state("review");
    assert_ne!(first["session_id"], second["session_id"]);
    ok(
        f.cmd(&["run", "--thread", "review", "--prompt", "review-message"])
            .output()
            .unwrap(),
    );
    assert_eq!(f.state("review"), second);
    assert_eq!(f.state("main"), first);
    ok(f.chat(&["archive", "--thread", "review"]).output().unwrap());
    error(
        f.chat(&["open", "--thread", "review"]).output().unwrap(),
        "archivé",
    );
    error(
        f.chat(&["send", "--thread", "review", "--prompt", "ignored"])
            .output()
            .unwrap(),
        "archivé",
    );
    let list = f.json(&["list", "--json"]);
    assert_eq!(list[0]["name"], "main");
    assert_eq!(list[1]["archived"], true);
    assert_eq!(list[1]["last_run"]["thread"], "review");
    ok(f.chat(&["reopen", "--thread", "review"]).output().unwrap());
    ok(f.chat(&["open", "--thread", "review"]).output().unwrap());
    assert_eq!(f.state("review"), second);
    let transcript = f.bot.join(format!(
        "transcript-{}",
        second["session_id"].as_str().unwrap()
    ));
    assert_eq!(
        fs::read_to_string(transcript).unwrap(),
        "interactive\nreview-message\ninteractive\n"
    );
    error(
        f.chat(&["new", "--name", "../evil"]).output().unwrap(),
        "invalide",
    );
    assert!(!f.tmp.path().join("evil").exists());
    error(
        f.chat(&["open", "--thread", "unknown"]).output().unwrap(),
        "inconnu",
    );
    ok(f.chat(&["archive", "--thread", "main"]).output().unwrap());
    error(
        f.cmd(&["run", "--prompt", "not now"]).output().unwrap(),
        "archivé",
    );
    ok(f.chat(&["reopen", "--thread", "main"]).output().unwrap());
    assert_eq!(f.state("main"), first);
}

#[test]
fn busy_bot_queues_and_drains_fifo_without_polluting_wake_json() {
    let f = Fixture::new();
    fs::write(f.bot.join("hold-slow"), "").unwrap();
    let child = f
        .cmd(&["run", "--prompt", "slow", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    f.wait_file("slow-ready");
    let first = f.json(&["send", "--prompt", "one", "--json"]);
    let second = f.json(&["send", "--prompt", "two", "--json"]);
    assert_eq!(first["status"], "queued");
    assert_eq!(second["status"], "queued");
    assert_eq!(f.json(&["queue", "--json"]).as_array().unwrap().len(), 2);
    fs::remove_file(f.bot.join("hold-slow")).unwrap();
    let output: Value = serde_json::from_str(&ok(child.wait_with_output().unwrap())).unwrap();
    assert_eq!(output["status"], "succeeded");
    let records = f.json(&["queue", "--json"]);
    assert_eq!(records[0]["id"], first["id"]);
    assert_eq!(records[1]["id"], second["id"]);
    assert_eq!(records[0]["status"], "succeeded");
    assert_eq!(records[1]["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.bot.join("observed-order")).unwrap(),
        "slow\none\ntwo\n"
    );
}

#[test]
fn native_terminal_holds_lock_and_drains_messages_on_close() {
    let f = Fixture::new();
    fs::write(f.bot.join("hold-native"), "").unwrap();
    let child = f
        .chat(&["open"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    f.wait_file("native-ready");
    let message = f.json(&["send", "--prompt", "after-native", "--json"]);
    assert_eq!(message["status"], "queued");
    error(
        f.chat(&["archive", "--thread", "main"]).output().unwrap(),
        "déjà en cours",
    );
    assert!(!f.bot.join("observed-order").exists());
    fs::remove_file(f.bot.join("hold-native")).unwrap();
    ok(child.wait_with_output().unwrap());
    assert_eq!(f.json(&["queue", "--json"])[0]["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.bot.join("observed-order")).unwrap(),
        "after-native\n"
    );
}

#[test]
fn durable_pending_and_explicit_retry_after_failure() {
    let f = Fixture::new();
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(f.bot.join(".run.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    let queued = f.json(&["send", "--prompt", "fail", "--json"]);
    assert_eq!(queued["status"], "queued");
    drop(lock); // Simulate process loss before the pending queue was drained.
    error(
        f.chat(&["archive", "--thread", "main"]).output().unwrap(),
        "attente",
    );
    ok(f.chat(&["drain"]).output().unwrap());
    let rows = f.json(&["queue", "--json"]);
    assert_eq!(rows[0]["status"], "failed");
    let id = queued["id"].as_str().unwrap();
    ok(f.chat(&["retry", "--id", id]).output().unwrap());
    let rows = f.json(&["queue", "--json"]);
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(rows[1]["retry_of"], id);
    assert_eq!(rows[1]["status"], "failed");
    assert!(
        !f.chat(&["retry", "--id", id])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn thread_storage_does_not_follow_symlinks() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let external = f.tmp.path().join("outside");
    fs::create_dir(&external).unwrap();
    symlink(&external, f.bot.join("chats")).unwrap();
    error(
        f.chat(&["new", "--name", "review"]).output().unwrap(),
        "dossier",
    );
    assert_eq!(fs::read_dir(external).unwrap().count(), 0);
}

#[test]
fn killed_wrapper_does_not_unlock_while_native_engine_is_alive() {
    let f = Fixture::new();
    fs::write(f.bot.join("hold-native"), "").unwrap();
    let mut child = f
        .chat(&["open"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    f.wait_file("native-ready");
    child.kill().unwrap(); // Kill only Botinuum, not the native engine.
    child.wait().unwrap();
    let first = f.json(&["send", "--prompt", "first", "--json"]);
    let second = f.json(&["send", "--prompt", "second", "--json"]);
    assert_eq!(first["status"], "queued");
    assert_eq!(second["status"], "queued");
    error(
        f.cmd(&["run", "--prompt", "must-not-overlap"])
            .output()
            .unwrap(),
        "déjà en cours",
    );
    assert!(!f.bot.join("observed-order").exists());
    // The engine can close normally; the inherited lock then releases.
    fs::remove_file(f.bot.join("hold-native")).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.bot.join(".run.lock"))
        .unwrap();
    let start = Instant::now();
    loop {
        if FileExt::try_lock_exclusive(&lock).is_ok() {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "Native engine leaked its run lock"
        );
        thread::sleep(Duration::from_millis(20));
    }
    drop(lock);
    ok(f.chat(&["drain"]).output().unwrap());
    assert_eq!(
        fs::read_to_string(f.bot.join("observed-order")).unwrap(),
        "first\nsecond\n"
    );
    let records = f.json(&["queue", "--json"]);
    assert_eq!(records[0]["status"], "succeeded");
    assert_eq!(records[1]["status"], "succeeded");
}

#[test]
fn resetting_session_with_pending_messages_is_refused() {
    let f = Fixture::new();
    ok(f.cmd(&["run", "--prompt", "initial"]).output().unwrap());
    let previous = f.state("main");
    let id = previous["session_id"].as_str().unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(f.bot.join(".run.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    assert_eq!(
        f.json(&["send", "--prompt", "pending", "--json"])["status"],
        "queued"
    );
    drop(lock);
    error(
        f.cmd(&["reset-session", "--expect", id]).output().unwrap(),
        "attendent",
    );
    assert_eq!(f.state("main"), previous);
    ok(f.chat(&["drain"]).output().unwrap());
    ok(f.cmd(&["reset-session", "--expect", id]).output().unwrap());
    assert!(!f.bot.join("state.json").exists());
}

#[test]
fn inaccessible_execution_lock_does_not_submit_a_message() {
    let f = Fixture::new();
    let outside = f.tmp.path().join("outside");
    fs::write(&outside, "untouched").unwrap();
    std::os::unix::fs::symlink(&outside, f.bot.join(".run.lock")).unwrap();
    error(
        f.chat(&["send", "--prompt", "must-not-submit", "--json"])
            .output()
            .unwrap(),
        "fichier ordinaire",
    );
    assert_eq!(f.json(&["queue", "--json"]), serde_json::json!([]));
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
}
