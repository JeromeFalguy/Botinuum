#![cfg(unix)]
use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
    time::{Duration, Instant},
};
use tempfile::{TempDir, tempdir};

struct TestBot {
    temp: TempDir,
    bot: PathBuf,
    db: PathBuf,
}
impl TestBot {
    fn new() -> Self {
        let temp = tempdir().unwrap();
        let bot = temp.path().join("bot");
        let db = temp.path().join("items.sqlite");
        let fixture = temp.path().join("claude");
        fs::write(&fixture, r#"#!/bin/sh
set -eu
if [ "$1" = --version ]; then echo '2.1.353 (Claude Code)'; exit 0; fi
id=''
while [ "$#" -gt 0 ]; do
  case "$1" in --session-id|--resume) id="$2"; shift;; esac
  shift
done
test -n "$id"
cat > last-input.txt
printf 'attempt\n' >> attempts.txt
test "${TEST_FAIL_MODEL:-0}" != 1
if [ "${TEST_BACKGROUND_HELPER:-0}" = 1 ]; then
    sleep 3 </dev/null >/dev/null 2>&1 &
    echo "$!" > background.pid
fi
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Result for recipient"}\n' "$id"
"#).unwrap();
        fs::set_permissions(fixture, fs::Permissions::from_mode(0o700)).unwrap();
        let a = Self { temp, bot, db };
        success(
            a.cmd()
                .args(["bot", "init", "--id", "review", "--dir"])
                .arg(&a.bot)
                .output()
                .unwrap(),
        );
        a
    }
    fn cmd(&self) -> Command {
        let path = env::var_os("PATH").unwrap_or_default();
        let joined = env::join_paths(
            std::iter::once(self.temp.path().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.arg("--db")
            .arg(&self.db)
            .env("PATH", joined)
            .env_remove("TEST_FAIL_MODEL");
        c
    }
    fn automation(&self, action: &str) -> Command {
        let mut c = self.cmd();
        c.args(["bot", "automation", action, "--dir"])
            .arg(&self.bot);
        c
    }
    fn wake(&self, name: &str) -> Command {
        let mut c = self.cmd();
        c.args(["bot", "wake", "--dir"])
            .arg(&self.bot)
            .args(["--trigger", name, "--json"]);
        c
    }
    fn rule(&self, name: &str, rule: Value) {
        let path = self.bot.join("bot.json");
        let mut config = read(&path);
        config["triggers"][name] = rule;
        fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    }
    fn attempts(&self) -> usize {
        fs::read_to_string(self.bot.join("attempts.txt"))
            .unwrap_or_default()
            .lines()
            .count()
    }
    fn history(&self) -> Vec<Value> {
        serde_json::from_slice(&success(
            self.cmd()
                .args(["bot", "history", "--json", "--dir"])
                .arg(&self.bot)
                .output()
                .unwrap(),
        ))
        .unwrap()
    }
    fn deliveries(&self) -> Vec<Value> {
        serde_json::from_slice(&success(
            self.automation("deliveries")
                .arg("--json")
                .output()
                .unwrap(),
        ))
        .unwrap()
    }
}
fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn success(o: Output) -> Vec<u8> {
    assert!(
        o.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    o.stdout
}
fn status(o: Output, success_expected: bool) -> Value {
    assert_eq!(
        o.status.success(),
        success_expected,
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn finished_engine_releases_lock_even_if_a_helper_inherits_it() {
    let a = TestBot::new();
    a.rule("signal", json!({"type":"event","prompt":"Work"}));
    success(
        a.wake("signal")
            .args(["--event-id", "background-helper"])
            .env("TEST_BACKGROUND_HELPER", "1")
            .output()
            .unwrap(),
    );
    assert!(a.bot.join("background.pid").is_file());
    let message = status(
        a.cmd()
            .args([
                "bot",
                "chat",
                "send",
                "--prompt",
                "Follow up",
                "--json",
                "--dir",
            ])
            .arg(&a.bot)
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(message["status"], "succeeded", "{message}");
    assert_eq!(a.attempts(), 2);
}

#[test]
fn relivers_original_scheduled_result_after_outbox_preparation_failure() {
    let a = TestBot::new();
    a.rule(
        "periodic",
        json!({
            "type":"schedule","prompt":"Work",
            "schedule":{"cron":"* * * * *","timezone":"UTC"},
            "destination":{"type":"notification"},
        }),
    );
    let outbox = a.bot.join("deliveries");
    fs::write(&outbox, "unavailable outbox").unwrap();
    success(
        a.cmd()
            .args(["bot", "scheduler", "tick", "--json", "--root"])
            .arg(a.temp.path())
            .output()
            .unwrap(),
    );
    let runs = a.history();
    assert_eq!(runs[0]["status"], "succeeded", "{runs:?}");
    assert_eq!(runs[0]["delivery_status"], "failed", "{runs:?}");
    let id = runs[0]["id"].as_str().unwrap();
    assert_eq!(a.attempts(), 1);
    assert_eq!(
        a.deliveries()[0]["envelope"]["response"],
        "Result for recipient"
    );
    assert!(
        !a.automation("retry")
            .args(["--run-id", id])
            .output()
            .unwrap()
            .status
            .success()
    );

    fs::remove_file(outbox).unwrap();
    let delivery = status(
        a.automation("retry-delivery")
            .args(["--run-id", id, "--json"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(delivery["status"], "delivered");
    assert_eq!(a.history()[0]["delivery_status"], "delivered");
    assert_eq!(
        a.deliveries()[0]["envelope"]["response"],
        "Result for recipient"
    );
    assert_eq!(a.attempts(), 1);
}

#[test]
fn command_precheck_decision_timeout_and_explicit_one_time_bypass() {
    let a = TestBot::new();
    a.rule("check", json!({
        "type":"schedule","prompt":"Work","preCheck":{
            "type":"command","command":"/bin/sh","args":["-c","printf 'NOT_READY'; printf 'diagnostic' >&2; exit 1"],"timeoutSeconds":2
        }
    }));
    let skipped = status(a.wake("check").output().unwrap(), true);
    assert_eq!(skipped["status"], "skipped");
    assert_eq!(skipped["precheck"]["decision"], "skipped");
    assert_eq!(skipped["precheck"]["command"]["stdout"], "NOT_READY");
    assert_eq!(skipped["precheck"]["command"]["stderr"], "diagnostic");
    assert_eq!(a.attempts(), 0);
    let forced = status(
        a.automation("run")
            .args(["--trigger", "check", "--ignore-precheck", "--json"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(forced["status"], "succeeded");
    assert_eq!(forced["precheck"]["decision"], "bypassed");
    assert_eq!(a.attempts(), 1);
    assert_eq!(
        status(a.wake("check").output().unwrap(), true)["status"],
        "skipped"
    );
    assert_eq!(a.attempts(), 1);
    a.rule("check", json!({
        "type":"schedule","prompt":"Work","preCheck":{
            "type":"command","command":"/bin/sh","args":["-c","sleep 10 & wait"],"timeoutSeconds":1
        }
    }));
    let start = Instant::now();
    let timed = status(a.wake("check").output().unwrap(), false);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(timed["status"], "precheck_error");
    assert_eq!(timed["precheck"]["command"]["status"], "timed_out");
    assert_eq!(a.attempts(), 1);
    // No descendant from the pre-check retains the bot run lock.
    let forced = status(
        a.automation("run")
            .args(["--trigger", "check", "--ignore-precheck", "--json"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(forced["status"], "succeeded");
}

#[test]
fn pause_busy_resume_and_manual_run_have_distinct_admission_semantics() {
    let a = TestBot::new();
    a.rule("first", json!({"type":"event","prompt":"One"}));
    a.rule("second", json!({"type":"event","prompt":"Two"}));
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    success(
        a.automation("pause")
            .args(["--trigger", "first"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        status(
            a.wake("second")
                .args(["--event-id", "busy"])
                .output()
                .unwrap(),
            false
        )["status"],
        "busy"
    );
    drop(lock);
    assert_eq!(
        status(
            a.wake("first")
                .args(["--event-id", "held"])
                .output()
                .unwrap(),
            false
        )["status"],
        "paused"
    );
    assert!(a.history().is_empty());
    assert_eq!(
        status(
            a.wake("second")
                .args(["--event-id", "now"])
                .output()
                .unwrap(),
            true
        )["status"],
        "succeeded"
    );
    success(a.automation("pause").output().unwrap());
    assert_eq!(
        status(
            a.wake("second")
                .args(["--event-id", "another"])
                .output()
                .unwrap(),
            false
        )["status"],
        "paused"
    );
    assert_eq!(
        status(
            a.automation("run")
                .args(["--trigger", "first", "--event-id", "manual", "--json"])
                .output()
                .unwrap(),
            true
        )["status"],
        "succeeded"
    );
    success(a.automation("resume").output().unwrap());
    assert_eq!(
        status(
            a.wake("first")
                .args(["--event-id", "held"])
                .output()
                .unwrap(),
            false
        )["status"],
        "paused"
    );
    success(
        a.automation("resume")
            .args(["--trigger", "first"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        status(
            a.wake("first")
                .args(["--event-id", "held"])
                .output()
                .unwrap(),
            true
        )["status"],
        "succeeded"
    );
    assert_eq!(a.attempts(), 3);
}

#[test]
fn retry_preserves_original_event_payload_time_thread_and_todo() {
    let a = TestBot::new();
    a.rule(
        "issue",
        json!({"type":"event","prompt":"Analyze","thread":{"type":"new"}}),
    );
    let payload = a.temp.path().join("payload.json");
    fs::write(
        &payload,
        r#"{"number":42,"marker":"original-private-data"}"#,
    )
    .unwrap();
    let failed = status(
        a.wake("issue")
            .args(["--event-id", "issue-42", "--event-data"])
            .arg(&payload)
            .env("TEST_FAIL_MODEL", "1")
            .output()
            .unwrap(),
        false,
    );
    assert_eq!(failed["status"], "failed");
    assert!(failed["thread"].as_str().unwrap().starts_with("auto-"));
    let id = failed["id"].as_str().unwrap();
    let at = failed["original_at_unix"].as_u64().unwrap();
    assert!(!failed.to_string().contains("original-private-data"));
    fs::write(&payload, r#"{"number":999,"marker":"replacement"}"#).unwrap();
    let retry = status(
        a.automation("retry")
            .args(["--run-id", id, "--json"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(retry["status"], "succeeded");
    assert_eq!(retry["original_at_unix"], failed["original_at_unix"]);
    assert_eq!(retry["thread"], failed["thread"]);
    assert_eq!(retry["session_id"], failed["session_id"]);
    assert_eq!(retry["retry_of"], failed["id"]);
    let input = fs::read_to_string(a.bot.join("last-input.txt")).unwrap();
    assert!(input.contains(&format!("Unix UTC) : {at}")));
    assert!(input.contains("original-private-data"));
    assert!(!input.contains("replacement"));
    assert!(
        !a.automation("retry")
            .args(["--run-id", id, "--json"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        status(
            a.wake("issue")
                .args(["--event-id", "issue-42", "--event-data"])
                .arg(&payload)
                .output()
                .unwrap(),
            true
        )["status"],
        "duplicate"
    );
    assert_eq!(a.history().len(), 2);
    assert_eq!(a.attempts(), 2);
    assert_eq!(fs::read_dir(a.bot.join("chats")).unwrap().count(), 1);
}

#[test]
fn results_route_to_distinct_inboxes_without_new_model_turn_or_replay() {
    let a = TestBot::new();
    success(
        a.cmd()
            .args(["bot", "chat", "new", "--dir"])
            .arg(&a.bot)
            .args(["--name", "source"])
            .output()
            .unwrap(),
    );
    a.rule(
        "report",
        json!({
            "type":"event","prompt":"Report","thread":{"type":"existing","name":"source"},
            "destination":{"type":"thread","thread":"main"}
        }),
    );
    let run = status(
        a.wake("report")
            .args(["--event-id", "report-1"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(run["thread"], "source");
    let records: Vec<Value> = serde_json::from_slice(&success(
        a.cmd()
            .args(["bot", "chat", "results", "--dir"])
            .arg(&a.bot)
            .args(["--thread", "main", "--json"])
            .output()
            .unwrap(),
    ))
    .unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["envelope"]["run_id"], run["id"]);
    assert_eq!(records[0]["envelope"]["source_thread"], "source");
    assert_eq!(records[0]["envelope"]["response"], "Result for recipient");
    assert!(
        !a.bot.join("state.json").exists(),
        "destination must not start a conversation"
    );
    assert_eq!(
        status(
            a.wake("report")
                .args(["--event-id", "report-1"])
                .output()
                .unwrap(),
            true
        )["status"],
        "duplicate"
    );
    assert_eq!(a.attempts(), 1);
    a.rule("notification", json!({"type":"schedule","prompt":"Notify","thread":{"type":"new"},"destination":{"type":"notification"}}));
    let n = status(a.wake("notification").output().unwrap(), true);
    assert_ne!(n["thread"], run["thread"]);
    let notifications: Vec<Value> = serde_json::from_slice(&success(
        a.automation("deliveries")
            .args(["--notifications", "--json"])
            .output()
            .unwrap(),
    ))
    .unwrap();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0]["envelope"]["run_id"], n["id"]);
    assert_eq!(a.attempts(), 2);
}

#[test]
fn bridge_failure_never_relaunches_model_and_explicit_retry_uses_same_envelope() {
    let a = TestBot::new();
    a.rule("external",json!({
        "type":"event","prompt":"Report","destination":{
            "type":"external","command":"/bin/sh","args":["-c","cat > bridge.json; test -f bridge-ready"],"timeoutSeconds":2
        }
    }));
    let run = status(
        a.wake("external")
            .args(["--event-id", "bridge-1"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(run["status"], "succeeded");
    assert!(run["delivery_error"].is_string());
    let first = read(&a.bot.join("bridge.json"));
    assert_eq!(first["run_id"], run["id"]);
    assert_eq!(a.deliveries()[0]["report"]["status"], "failed");
    assert_eq!(
        status(
            a.wake("external")
                .args(["--event-id", "bridge-1"])
                .output()
                .unwrap(),
            true
        )["status"],
        "duplicate"
    );
    assert_eq!(a.attempts(), 1);
    let id = run["id"].as_str().unwrap();
    fs::write(
        a.bot.join("runs").join(format!("{id}.delivery")),
        "invalid recovery",
    )
    .unwrap();
    let failed_again = status(
        a.automation("retry-delivery")
            .args(["--run-id", id, "--json"])
            .output()
            .unwrap(),
        false,
    );
    assert_eq!(failed_again["status"], "failed");
    assert_eq!(failed_again["attempts"], 2);
    assert!(
        a.history()[0]["delivery_error"]
            .as_str()
            .unwrap()
            .contains("tentative 2")
    );
    fs::write(a.bot.join("bridge-ready"), "").unwrap();
    let report = status(
        a.automation("retry-delivery")
            .args(["--run-id", id, "--json"])
            .output()
            .unwrap(),
        true,
    );
    assert_eq!(report["status"], "delivered");
    assert_eq!(read(&a.bot.join("bridge.json")), first);
    assert_eq!(a.attempts(), 1);
    assert_eq!(a.history().len(), 1);
    assert!(a.history()[0]["delivery_error"].is_null());
    assert_eq!(a.history()[0]["delivery_status"], "delivered");
    // Simulate crash before summary refresh: human history follows outbox.
    let log = fs::read_dir(a.bot.join("runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut stale = read(&log);
    stale["delivery_error"] = json!("ancien échec");
    stale["delivery_status"] = json!("failed");
    fs::write(log, serde_json::to_vec(&stale).unwrap()).unwrap();
    assert!(a.history()[0]["delivery_error"].is_null());
    assert_eq!(a.history()[0]["delivery_status"], "delivered");
    assert!(
        !a.automation("retry-delivery")
            .args(["--run-id", id])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn crash_after_prepared_result_recovers_success_without_replaying_model() {
    let a = TestBot::new();
    a.rule(
        "notify",
        json!({"type":"event","prompt":"Report","destination":{"type":"notification"}}),
    );
    let run = status(
        a.wake("notify")
            .args(["--event-id", "crash-1"])
            .output()
            .unwrap(),
        true,
    );
    let id = run["id"].as_str().unwrap();
    // Simulate process death after publishing the pending envelope but before
    // publishing the final model-success journal or touching the destination.
    let log = fs::read_dir(a.bot.join("runs"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut unknown = read(&log);
    unknown["status"] = json!("running");
    unknown["finished_at_unix"] = Value::Null;
    fs::write(&log, serde_json::to_vec(&unknown).unwrap()).unwrap();
    let delivery = a.bot.join("deliveries").join(format!("{id}.json"));
    let mut record = read(&delivery);
    record["report"]["status"] = json!("pending");
    record["report"]["attempts"] = json!(0);
    fs::write(&delivery, serde_json::to_vec(&record).unwrap()).unwrap();
    fs::remove_file(
        a.bot
            .join("deliveries/notifications")
            .join(format!("{id}.json")),
    )
    .unwrap();
    assert_eq!(
        status(
            a.wake("notify")
                .args(["--event-id", "crash-1"])
                .output()
                .unwrap(),
            false
        )["status"],
        "uncertain"
    );
    assert!(
        !a.automation("retry")
            .args(["--run-id", id])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(
        status(
            a.automation("retry-delivery")
                .args(["--run-id", id, "--json"])
                .output()
                .unwrap(),
            true
        )["status"],
        "delivered"
    );
    assert_eq!(a.history()[0]["status"], "succeeded");
    assert_eq!(
        status(
            a.wake("notify")
                .args(["--event-id", "crash-1"])
                .output()
                .unwrap(),
            true
        )["status"],
        "duplicate"
    );
    assert_eq!(a.attempts(), 1);
}

#[test]
fn escaped_precheck_output_does_not_make_journal_unreadable_or_notify_on_skip() {
    let a = TestBot::new();
    a.rule("escaped", json!({
        "type":"schedule","prompt":"Must skip","preCheck":{
            "type":"command","command":"/bin/sh","args":["-c","head -c 8192 /dev/zero; head -c 8192 /dev/zero >&2; exit 1"],"timeoutSeconds":2
        }
    }));
    let notifier = a.temp.path().join("notifier");
    // Absolute output path independent of shell expansion in notifier script.
    fs::write(
        &notifier,
        format!(
            "#!/bin/sh\ncat > '{}'\n",
            a.temp.path().join("notice.json").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&notifier, fs::Permissions::from_mode(0o700)).unwrap();
    let path = env::join_paths(
        std::iter::once(a.temp.path().to_path_buf())
            .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
    )
    .unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/wake-and-notify.sh");
    let result = Command::new("sh")
        .arg(script)
        .args(["--dir"])
        .arg(&a.bot)
        .args(["--trigger", "escaped"])
        .env("PATH", path)
        .env("BOTINUUM_NOTIFY", &notifier)
        .env("BOTINUUM_BIN", env!("CARGO_BIN_EXE_botinuum"))
        .output()
        .unwrap();
    let result = status(result, true);
    assert_eq!(result["status"], "skipped");
    assert_eq!(result["precheck"]["command"]["status"], "failed");
    assert!(
        !a.temp.path().join("notice.json").exists(),
        "nested status must not trigger notifier"
    );
    assert_eq!(a.history().len(), 1);
    assert_eq!(a.attempts(), 0);
}

#[test]
#[cfg(target_os = "linux")]
fn killed_wake_wrapper_does_not_leave_command_or_run_lock_past_deadline() {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let a = TestBot::new();
    a.rule("deadline", json!({
        "type":"schedule","prompt":"Must not run","preCheck":{
            "type":"command","command":"/bin/sh","args":["-c","echo $$ > check.pid; sleep 20"],"timeoutSeconds":1
        }
    }));
    let mut wake = a.wake("deadline");
    wake.process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut wrapper = wake.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !a.bot.join("check.pid").is_file() {
        assert!(Instant::now() < deadline, "pre-check did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid: i32 = fs::read_to_string(a.bot.join("check.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Simulate entire outer relay wake group termination, not only the wrapper.
    // SAFETY: this test launched a new group whose leader is wrapper.id().
    unsafe {
        libc::kill(-(wrapper.id() as i32), libc::SIGKILL);
    }
    wrapper.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(4);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    loop {
        if lock.try_lock_exclusive().is_ok() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "supervised command retained the bot lock past its deadline"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(lock);
    // The worker is reaped by the surviving supervisor. Check that the exact
    // launched shell no longer exists (allow a zombie only until reaped).
    let proc_state = fs::read_to_string(format!("/proc/{pid}/stat")).ok();
    assert!(
        proc_state.as_ref().is_none_or(|s| s
            .split_once(") ")
            .is_some_and(|(_, rest)| rest.starts_with('Z'))),
        "pre-check child survived the deadline: {proc_state:?}"
    );
    assert_eq!(a.attempts(), 0);
    assert_eq!(a.history()[0]["status"], "running");
    assert_eq!(
        status(
            a.automation("run")
                .args(["--trigger", "deadline", "--ignore-precheck", "--json"])
                .output()
                .unwrap(),
            true
        )["status"],
        "succeeded"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn deliberately_detached_descendant_cannot_retain_the_bot_run_lock() {
    let a = TestBot::new();
    a.rule("detach", json!({
        "type":"schedule","prompt":"Must not run","preCheck":{
            "type":"command","command":"/bin/sh","args":["-c","setsid sh -c 'echo $$ > escaped.pid; sleep 20' & wait"],"timeoutSeconds":1
        }
    }));
    let result = a.wake("detach").output().unwrap();
    // Always clean up the test-owned detached group after the regression.
    let pid: i32 = fs::read_to_string(a.bot.join("escaped.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    let acquired = lock.try_lock_exclusive().is_ok();
    // SAFETY: setsid in the fixture created its own test-owned process group.
    unsafe {
        libc::kill(-pid, libc::SIGKILL);
    }
    assert!(acquired, "detached command inherited supervisor run lock");
    assert_eq!(
        status(result, false)["precheck"]["command"]["status"],
        "timed_out"
    );
    assert_eq!(a.attempts(), 0);
}
