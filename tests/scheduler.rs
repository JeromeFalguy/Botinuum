#![cfg(unix)]

use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{SystemTime, UNIX_EPOCH},
};
use tempfile::{TempDir, tempdir};

struct Host {
    root: TempDir,
    bots: PathBuf,
}

impl Host {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let bots = root.path().join("bots");
        fs::create_dir(&bots).unwrap();
        let fixture = root.path().join("claude");
        fs::write(
            &fixture,
            r#"#!/bin/sh
set -eu
if [ "$1" = --version ]; then
    echo '2.1.353 (Claude Code)'
    exit 0
fi
id=''
while [ "$#" -gt 0 ]; do
    case "$1" in --session-id|--resume) id="$2"; shift;; esac
    shift
done
test -n "$id"
cat > last-input.txt
printf 'attempt\n' >> attempts.txt
test "${TEST_SCHEDULER_FAIL:-0}" != 1
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Scheduled response"}\n' "$id"
"#,
        )
        .unwrap();
        fs::set_permissions(fixture, fs::Permissions::from_mode(0o700)).unwrap();
        Self { root, bots }
    }

    fn command(&self) -> Command {
        let path = env::var_os("PATH").unwrap_or_default();
        let joined = env::join_paths(
            std::iter::once(self.root.path().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        cmd.arg("--db")
            .arg(self.root.path().join("items.sqlite"))
            .env("PATH", joined)
            .env_remove("TEST_SCHEDULER_FAIL");
        cmd
    }

    fn bot(&self, name: &str) -> PathBuf {
        let dir = self.bots.join(name);
        success(
            self.command()
                .args(["bot", "init", "--id", name, "--dir"])
                .arg(&dir)
                .output()
                .unwrap(),
        );
        let path = dir.join("bot.json");
        let mut cfg = read(&path);
        cfg["triggers"]["periodic"] = json!({
            "type":"schedule", "prompt":"Scheduled task",
            "schedule":{"cron":"* * * * *", "timezone":"UTC"}
        });
        write(&path, &cfg);
        dir
    }

    fn tick(&self) -> Command {
        let mut cmd = self.command();
        cmd.args(["bot", "scheduler", "tick", "--root"])
            .arg(&self.bots)
            .arg("--json");
        cmd
    }
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn write(path: &Path, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn history(dir: &Path) -> Vec<Value> {
    fs::read_dir(dir.join("runs"))
        .unwrap()
        .map(|f| read(&f.unwrap().path()))
        .collect()
}

fn minute() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 60
        * 60
}

#[test]
fn scheduler_busy_slot_persists_and_other_bot_runs() {
    let host = Host::new();
    let busy = host.bot("busy");
    let other = host.bot("other");
    let run_lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(busy.join(".run.lock"))
        .unwrap();
    run_lock.lock_exclusive().unwrap();
    let report: Value = serde_json::from_str(&success(host.tick().output().unwrap())).unwrap();
    assert_eq!(report.as_array().unwrap().len(), 2);
    assert_eq!(report[0]["events"][0]["status"], "busy");
    assert_eq!(report[1]["events"][0]["status"], "finished");
    let pending = read(&busy.join("scheduler.json"))["triggers"]["periodic"]["pending_at_unix"]
        .as_u64()
        .unwrap();
    assert!(history(&busy).is_empty());
    assert_eq!(history(&other).len(), 1);
    drop(run_lock);
    success(host.tick().output().unwrap());
    let runs = history(&busy);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["scheduled_at_unix"], pending);
    assert_eq!(runs[0]["status"], "succeeded");
    assert!(
        read(&busy.join("scheduler.json"))["triggers"]["periodic"]["pending_at_unix"].is_null()
    );
    assert_eq!(
        fs::read_to_string(busy.join("attempts.txt")).unwrap(),
        "attempt\n"
    );
}

#[test]
fn stale_pending_for_recorded_occurrence_is_never_replayed_even_after_failure() {
    let host = Host::new();
    let bot = host.bot("failure");
    success(
        host.tick()
            .env("TEST_SCHEDULER_FAIL", "1")
            .output()
            .unwrap(),
    );
    let runs = history(&bot);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["status"], "failed");
    let at = runs[0]["scheduled_at_unix"].as_u64().unwrap();
    let path = bot.join("scheduler.json");
    let mut state = read(&path);
    state["triggers"]["periodic"]["pending_at_unix"] = json!(at);
    // Avoid a minute boundary affecting the test: persist a synthetic cursor
    // later than now and recreate only the crash window under test.
    state["triggers"]["periodic"]["checked_at_unix"] = json!(minute() + 3600);
    write(&path, &state);
    let lock = fs::File::options()
        .read(true)
        .write(true)
        .open(bot.join(".run.lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    let queued: Value = serde_json::from_str(&success(
        host.command()
            .args([
                "bot",
                "chat",
                "send",
                "--prompt",
                "Message en attente",
                "--json",
                "--dir",
            ])
            .arg(&bot)
            .output()
            .unwrap(),
    ))
    .unwrap();
    assert_eq!(queued["status"], "queued");
    drop(lock);
    success(host.tick().output().unwrap());
    let runs = history(&bot);
    assert_eq!(runs.len(), 2);
    assert_eq!(
        runs.iter()
            .filter(|run| run["trigger_name"] == "periodic")
            .count(),
        1
    );
    assert!(
        runs.iter()
            .any(|run| run["trigger"] == "manual" && run["status"] == "succeeded")
    );
    assert!(read(&path)["triggers"]["periodic"]["pending_at_unix"].is_null());
    assert_eq!(
        fs::read_to_string(bot.join("attempts.txt")).unwrap(),
        "attempt\nattempt\n"
    );
}

#[test]
fn restart_coalesces_unseen_slots_to_latest_and_ignores_old_backlog() {
    let host = Host::new();
    let bot = host.bot("restart");
    let prior = minute().saturating_sub(600);
    let path = bot.join("scheduler.json");
    write(
        &path,
        &json!({"triggers":{"periodic":{
            "schedule":{"cron":"* * * * *","timezone":"UTC"},
            "checked_at_unix":prior,"pending_at_unix":null
        }}}),
    );
    let before = minute();
    success(host.tick().output().unwrap());
    let after = minute();
    let runs = history(&bot);
    assert_eq!(runs.len(), 1);
    let due = runs[0]["scheduled_at_unix"].as_u64().unwrap();
    assert!((before..=after).contains(&due));
    assert_eq!(runs[0]["status"], "succeeded");
}

#[test]
fn pause_resume_during_busy_turn_discards_only_selected_pending_occurrence() {
    let host = Host::new();
    let bot = host.bot("paused");
    let config_path = bot.join("bot.json");
    let mut cfg = read(&config_path);
    cfg["triggers"]["secondary"] = cfg["triggers"]["periodic"].clone();
    write(&config_path, &cfg);
    let run_lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(bot.join(".run.lock"))
        .unwrap();
    run_lock.lock_exclusive().unwrap();
    success(host.tick().output().unwrap());
    let state_path = bot.join("scheduler.json");
    let state = read(&state_path);
    let secondary_due = state["triggers"]["secondary"]["pending_at_unix"]
        .as_u64()
        .unwrap();
    assert!(state["triggers"]["periodic"]["pending_at_unix"].is_u64());
    for action in ["pause", "resume"] {
        success(
            host.command()
                .args(["bot", "automation", action, "--dir"])
                .arg(&bot)
                .args(["--trigger", "periodic"])
                .output()
                .unwrap(),
        );
        let state = read(&state_path);
        assert!(state["triggers"]["periodic"]["pending_at_unix"].is_null());
        assert_eq!(
            state["triggers"]["secondary"]["pending_at_unix"],
            secondary_due
        );
    }
    // Avoid flaky minute rollover after resuming and prove only the old
    // selected occurrence was canceled. Future real slots remain eligible.
    let mut state = read(&state_path);
    state["triggers"]["periodic"]["checked_at_unix"] = json!(minute() + 3600);
    write(&state_path, &state);
    drop(run_lock);
    success(host.tick().output().unwrap());
    let runs = history(&bot);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["trigger_name"], "secondary");
    assert_eq!(runs[0]["scheduled_at_unix"], secondary_due);
}

#[test]
fn changed_schedule_discards_old_pending_without_affecting_other_trigger() {
    let host = Host::new();
    let bot = host.bot("changed");
    let config_path = bot.join("bot.json");
    let mut cfg = read(&config_path);
    cfg["triggers"]["secondary"] = cfg["triggers"]["periodic"].clone();
    write(&config_path, &cfg);
    let run_lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(bot.join(".run.lock"))
        .unwrap();
    run_lock.lock_exclusive().unwrap();
    success(host.tick().output().unwrap());
    let state_path = bot.join("scheduler.json");
    let state = read(&state_path);
    let secondary_due = state["triggers"]["secondary"]["pending_at_unix"]
        .as_u64()
        .unwrap();
    assert!(state["triggers"]["periodic"]["pending_at_unix"].is_u64());
    // A syntactically valid cron without a possible calendar date, so there
    // cannot be a new due slot for this trigger after its configuration edit.
    cfg["triggers"]["periodic"]["schedule"]["cron"] = json!("0 0 31 2 *");
    write(&config_path, &cfg);
    drop(run_lock);
    success(host.tick().output().unwrap());
    let state = read(&state_path);
    assert!(state["triggers"]["periodic"]["pending_at_unix"].is_null());
    assert_eq!(
        state["triggers"]["periodic"]["schedule"]["cron"],
        "0 0 31 2 *"
    );
    let runs = history(&bot);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["trigger_name"], "secondary");
    assert_eq!(runs[0]["scheduled_at_unix"], secondary_due);
}

#[test]
fn concurrent_scheduler_processes_never_repeat_same_occurrence() {
    let host = Host::new();
    let bot = host.bot("concurrent");
    let at = minute().saturating_sub(60);
    // Seed a preexisting due slot as after restart, and suppress unrelated
    // later slots. Both ticks may observe this slot, but the per-bot run
    // lock and durable claim must admit only one model execution.
    let state_path = bot.join("scheduler.json");
    write(
        &state_path,
        &json!({"triggers":{"periodic":{
            "schedule":{"cron":"* * * * *","timezone":"UTC"},
            "checked_at_unix":minute()+3600,"pending_at_unix":at
        }}}),
    );
    let first = host
        .tick()
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let second = host
        .tick()
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    success(first.wait_with_output().unwrap());
    success(second.wait_with_output().unwrap());
    assert_eq!(history(&bot).len(), 1);
    assert_eq!(history(&bot)[0]["scheduled_at_unix"], at);
    assert_eq!(
        fs::read_to_string(bot.join("attempts.txt")).unwrap(),
        "attempt\n"
    );
    assert!(read(&state_path)["triggers"]["periodic"]["pending_at_unix"].is_null());
}
