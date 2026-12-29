#![cfg(unix)]
use fs2::FileExt;
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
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
        let bot = temp.path().join("un bot");
        let db = temp.path().join("ma todo.sqlite");
        let fixture = temp.path().join("claude");
        fs::write(&fixture,r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then
    printf '%s\n' "${TEST_CLAUDE_VERSION:-2.1.258} (Claude Code)"
    exit 0
fi
test "$1 $2 $3 $4 $5" = '--print --output-format json --system-prompt-snapshot off'
case "$6" in --append-system-prompt-file|--system-prompt-file) ;; *) exit 89;; esac
printf '%s' "$6" > "$TEST_OBSERVED.flag"
test -f AGENTS.md
test "$(cat CLAUDE.md)" = '@AGENTS.md'
test -n "$BOTINUUM_BOT"
cat "$7" > "$TEST_OBSERVED.prompt"
printf '%s\n' "$8" "$9" "$PWD" "$BOTINUUM_BOT" "$7" > "$TEST_OBSERVED.args"
cat > "$TEST_OBSERVED.input"
case "$8" in
  --session-id)
    "$TEST_BIN" --db "$TEST_DB" add --key premiere-tache --title "Action créée par l’agent" >/dev/null ;;
  --resume) ;;
  *) exit 88 ;;
esac
test "${TEST_FAILURE:-0}" != 1
id=$9
if [ "${TEST_FAILURE:-0}" = 2 ]; then id=00000000-0000-4000-8000-000000000001; fi
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Réponse simulée"}\n' "$id"
"#).unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
        let case = Self { temp, bot, db };
        succeeded(
            case.command()
                .args(["bot", "init", "--id", "revue", "--dir"])
                .arg(&case.bot)
                .output()
                .unwrap(),
        );
        case
    }
    fn command(&self) -> Command {
        let path = env::var_os("PATH").unwrap_or_default();
        let joined = env::join_paths(
            std::iter::once(self.temp.path().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        c.arg("--db")
            .arg(&self.db)
            .env("PATH", joined)
            .env("TEST_OBSERVED", self.temp.path().join("observed"))
            .env("TEST_BIN", env!("CARGO_BIN_EXE_botinuum"))
            .env("TEST_DB", &self.db)
            .env_remove("TEST_FAILURE")
            .env_remove("TEST_CLAUDE_VERSION");
        c
    }
    fn run(&self) -> Command {
        let mut c = self.command();
        c.args(["bot", "run", "--dir"])
            .arg(&self.bot)
            .args(["--prompt", "Réveil de test"]);
        c
    }
    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.bot.join("state.json")).unwrap()).unwrap()
    }
    fn runs(&self) -> Vec<Value> {
        fs::read_dir(self.bot.join("runs"))
            .unwrap()
            .map(|f| serde_json::from_slice(&fs::read(f.unwrap().path()).unwrap()).unwrap())
            .collect()
    }
    fn observed(&self, ext: &str) -> String {
        fs::read_to_string(self.temp.path().join(format!("observed.{ext}"))).unwrap()
    }
}
fn succeeded(o: Output) -> String {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}
fn failed(o: Output, reason: &str) {
    assert!(!o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stderr).contains(reason),
        "{:?}",
        o
    );
}

#[test]
fn same_session_after_soul_edit_and_todo_available_at_start() {
    let a = TestBot::new();
    fs::write(a.bot.join("SOUL.md"), "Commence par PAPRIKA.").unwrap();
    assert_eq!(succeeded(a.run().output().unwrap()), "Réponse simulée\n");
    let prompt = a.observed("prompt");
    assert!(prompt.contains("Commence par PAPRIKA."));
    assert!(prompt.contains("--bot revue add --key"));
    assert!(prompt.contains(a.db.to_str().unwrap()));
    assert_eq!(a.observed("input"), "Réveil de test");
    let first = a.observed("args");
    let first: Vec<_> = first.lines().collect();
    assert_eq!(first[0], "--session-id");
    assert_eq!(first[2], a.bot.canonicalize().unwrap().to_str().unwrap());
    assert_eq!(first[3], "revue");
    assert!(
        !Path::new(first[4]).exists(),
        "le prompt temporaire doit être supprimé"
    );
    let initial = a.state();
    assert_eq!(initial["session_id"], first[1]);
    let list = succeeded(
        a.command()
            .args(["--bot", "revue", "list", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(
        serde_json::from_str::<Value>(&list).unwrap()[0]["item_key"],
        "premiere-tache"
    );
    fs::write(a.bot.join("SOUL.md"), "Commence par CUMIN.").unwrap();
    fs::write(a.bot.join("MEMORY.md"), "Préfère les messages courts.").unwrap();
    succeeded(a.run().output().unwrap());
    assert!(a.observed("prompt").contains("Commence par CUMIN."));
    assert!(
        a.observed("prompt")
            .contains("Préfère les messages courts.")
    );
    assert!(!a.observed("prompt").contains("PAPRIKA"));
    let res = a.observed("args");
    let res: Vec<_> = res.lines().collect();
    assert_eq!(res[0], "--resume");
    assert_eq!(res[1], first[1]);
    assert_eq!(a.state(), initial);
    let runs = a.runs();
    assert_eq!(runs.len(), 2);
    assert!(
        runs.iter()
            .all(|r| r["status"] == "succeeded" && r["trigger"] == "manual")
    );
    assert!(runs.iter().any(|r| r["mode"] == "start"));
    assert!(runs.iter().any(|r| r["mode"] == "resume"));
    assert!(
        runs.iter()
            .all(|r| !r.to_string().contains("Réveil de test"))
    );
}

#[test]
fn explicit_reset_archives_failed_start_and_retries_with_a_new_id() {
    let a = TestBot::new();
    failed(
        a.run().env("TEST_FAILURE", "1").output().unwrap(),
        "Claude Code a échoué",
    );
    let prior = a.state();
    let previous_id = prior["session_id"].as_str().unwrap();
    let reset = |id: &str| {
        a.command()
            .args(["bot", "reset-session", "--expect", id, "--dir"])
            .arg(&a.bot)
            .output()
            .unwrap()
    };
    failed(reset("00000000-0000-4000-8000-000000000001"), "identifiant");
    assert_eq!(a.state(), prior);
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    FileExt::lock_exclusive(&lock).unwrap();
    failed(reset(previous_id), "déjà en cours");
    drop(lock);
    succeeded(reset(previous_id));
    let archived = fs::read_dir(&a.bot)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("session-archive-")
        })
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(archived).unwrap()).unwrap(),
        prior
    );
    assert!(!a.bot.join("state.json").exists());
    succeeded(a.run().output().unwrap());
    assert_ne!(a.state()["session_id"], previous_id);
    assert_eq!(a.runs().len(), 2);
}

#[test]
fn claude_receives_only_the_scoped_todo_and_memory_allow_rules() {
    let a = TestBot::new();
    let fixture = a.temp.path().join("claude");
    let script = fs::read_to_string(&fixture).unwrap();
    let script = script.replace(
        "printf '%s' \"$6\" >",
        r#"test "${10}" = "--mcp-config"
cp "${11}" "$TEST_OBSERVED.mcp-config"
test "${12}" = "--allowedTools"
printf '%s' "${13}" > "$TEST_OBSERVED.allowed"
test "$#" -eq 13
printf '%s' "$6" >"#,
    );
    fs::write(&fixture, script).unwrap();
    succeeded(a.run().output().unwrap());
    assert_eq!(
        a.observed("allowed"),
        "mcp__botinuum_todo__add,mcp__botinuum_todo__list,mcp__botinuum_todo__show,mcp__botinuum_todo__note,mcp__botinuum_todo__done,mcp__botinuum_todo__reopen,mcp__botinuum_todo__propose_automation,mcp__botinuum_todo__ask_task,mcp__botinuum_todo__wait_external,mcp__botinuum_todo__resolve_external,mcp__botinuum_todo__prepare_worktree,Edit(/MEMORY.md),Write(/MEMORY.md)"
    );
    let cfg: Value = serde_json::from_str(&a.observed("mcp-config")).unwrap();
    let server = &cfg["mcpServers"]["botinuum_todo"];
    assert_eq!(server["type"], "stdio");
    assert_eq!(
        server["args"],
        serde_json::json!([
            "--db", a.db, "--bot", "revue", "todo-mcp", "--dir", a.bot, "--thread", "main"
        ])
    );
    fs::remove_file(a.bot.join("MEMORY.md")).unwrap();
    succeeded(a.run().output().unwrap());
}

#[test]
fn old_state_without_profile_fields_resumes_without_moving_the_bot() {
    let a = TestBot::new();
    fs::write(a.bot.join("bot.json"), r#"{"id":"revue","agent":"claude"}"#).unwrap();
    succeeded(a.run().output().unwrap());
    let mut before = a.state();
    before.as_object_mut().unwrap().remove("profile");
    before.as_object_mut().unwrap().remove("protect_control");
    fs::write(
        a.bot.join("state.json"),
        serde_json::to_vec(&before).unwrap(),
    )
    .unwrap();
    succeeded(a.run().output().unwrap());
    assert_eq!(a.state(), before);
    let args = a.observed("args");
    assert_eq!(args.lines().next(), Some("--resume"));
    assert_eq!(args.lines().nth(2), a.bot.to_str());
}

#[test]
fn resume_failure_does_not_replace_the_session() {
    let a = TestBot::new();
    succeeded(a.run().output().unwrap());
    let saved = a.state();
    failed(
        a.run().env("TEST_FAILURE", "1").output().unwrap(),
        "n’est pas remplacée",
    );
    failed(
        a.run().env("TEST_FAILURE", "2").output().unwrap(),
        "autre identifiant",
    );
    assert_eq!(a.state(), saved);
    assert_eq!(
        a.runs().iter().filter(|r| r["status"] == "failed").count(),
        2
    );
    assert!(a.observed("args").starts_with("--resume\n"));
}

#[test]
fn rejects_old_claude_without_creating_a_session_and_does_not_reinit() {
    let a = TestBot::new();
    failed(
        a.run()
            .env("TEST_CLAUDE_VERSION", "2.1.256")
            .output()
            .unwrap(),
        "2.1.257",
    );
    assert!(!a.bot.join("state.json").exists());
    let path = a.bot.join("SOUL.md");
    fs::write(&path, "Consignes personnalisées.").unwrap();
    let repeated = a
        .command()
        .args(["bot", "init", "--id", "revue", "--dir"])
        .arg(&a.bot)
        .output()
        .unwrap();
    assert!(!repeated.status.success());
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        "Consignes personnalisées."
    );
}

#[test]
fn concurrent_run_is_rejected() {
    let a = TestBot::new();
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    FileExt::try_lock_exclusive(&file).unwrap();
    failed(a.run().output().unwrap(), "déjà en cours");
    assert!(a.runs().is_empty());
}

#[test]
fn codex_uses_the_same_thread_with_refreshed_instructions() {
    let a = TestBot::new();
    let dir = a.temp.path().join("codex bot");
    succeeded(
        a.command()
            .args([
                "bot",
                "init",
                "--id",
                "codex-revue",
                "--agent",
                "codex",
                "--dir",
            ])
            .arg(&dir)
            .output()
            .unwrap(),
    );
    assert!(dir.join("AGENTS.md").exists());
    assert!(!dir.join("CLAUDE.md").exists());
    let fixture = a.temp.path().join("codex");
    fs::write(&fixture, r#"#!/bin/sh
set -eu
if [ "$*" = 'mcp list --json' ]; then echo '[]'; exit 0; fi
test "$*" = app-server
test "$BOTINUUM_BOT" = codex-revue
test -f AGENTS.md
id=12345678-9abc-4def-8123-456789abcdef
while IFS= read -r line; do
    case "$line" in
      *'"method":"initialize"'*) echo '{"id":1,"result":{}}' ;;
      *'"method":"initialized"'*) ;;
      *'"method":"thread/start"'*)
        case "$line" in *'"developerInstructions"'*'[Contexte Botinuum]'*) ;; *) exit 91;; esac
        printf '%s\n' "$line" > "$TEST_OBSERVED.codex-params"
        printf '%s\n' PAPRIKA > "$TEST_OBSERVED.codex-mission"
        printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id" ;;
      *'"method":"thread/resume"'*)
        case "$line" in *'"threadId":"'"$id"'"'*) ;; *) exit 92;; esac
        printf '%s\n' "$line" > "$TEST_OBSERVED.codex-params"
        printf '%s\n' CUMIN > "$TEST_OBSERVED.codex-mission"
        printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id" ;;
      *'"method":"turn/start"'*)
        test -f state.json
        mission=$(cat "$TEST_OBSERVED.codex-mission")
        case "$line" in *'[Contexte Botinuum]'*"$mission"*'--bot codex-revue'*'Réveil de test'*) ;; *) exit 94;; esac
        printf '{"method":"item/completed","params":{"threadId":"%s","turnId":"turn-test","item":{"type":"agentMessage","text":"Réponse Codex simulée"}}}\n' "$id"
        printf '{"id":3,"result":{"turn":{"id":"turn-test","status":"inProgress"}}}\n'
        if [ "${TEST_FAILURE:-0}" = 1 ]; then status=failed; else status=completed; fi
        printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"turn-test","status":"%s"}}}\n' "$id" "$status" ;;
      *) exit 93 ;;
    esac
done
"#).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let run = || {
        let mut c = a.command();
        c.args(["bot", "run", "--dir"])
            .arg(&dir)
            .args(["--prompt", "Réveil de test"]);
        c
    };
    let params = || {
        let request: Value = serde_json::from_str(&a.observed("codex-params")).unwrap();
        request["params"].clone()
    };
    let config = dir.join("bot.json");
    let set_network = |setting: Option<bool>| {
        let mut bot_config = serde_json::json!({"id":"codex-revue","agent":"codex"});
        if let Some(setting) = setting {
            bot_config["codexNetworkAccess"] = setting.into();
        }
        fs::write(&config, serde_json::to_vec(&bot_config).unwrap()).unwrap();
    };
    let network_key = "sandbox_workspace_write.network_access";
    set_network(Some(true));
    fs::write(dir.join("SOUL.md"), "PAPRIKA").unwrap();
    assert_eq!(
        succeeded(run().output().unwrap()),
        "Réponse Codex simulée\n"
    );
    assert_eq!(params()["config"][network_key], true);
    assert_eq!(params()["sandbox"], "workspace-write");
    assert_eq!(params()["approvalPolicy"], "never");
    let state = fs::read(dir.join("state.json")).unwrap();
    let state_json: Value = serde_json::from_slice(&state).unwrap();
    assert_eq!(state_json["agent"], "codex");
    assert_eq!(
        state_json["session_id"],
        "12345678-9abc-4def-8123-456789abcdef"
    );
    fs::write(dir.join("SOUL.md"), "CUMIN").unwrap();
    set_network(None);
    succeeded(run().output().unwrap());
    assert!(
        params()["config"]
            .get("sandbox_workspace_write.network_access")
            .is_none()
    );
    assert_eq!(
        params()["config"]["mcp_servers.botinuum_todo.default_tools_approval_mode"],
        "approve"
    );
    set_network(Some(false));
    failed(
        run().env("TEST_FAILURE", "1").output().unwrap(),
        "Codex a signalé un échec",
    );
    assert_eq!(params()["config"][network_key], false);
    assert_eq!(fs::read(dir.join("state.json")).unwrap(), state);
    fs::write(config, r#"{"id":"codex-revue","agent":"claude"}"#).unwrap();
    failed(run().output().unwrap(), "moteur");
}

#[test]
fn scheduled_wakes_skip_without_model_and_event_replays_do_not_start_twice() {
    let a = TestBot::new();
    fs::write(a.bot.join("bot.json"), r#"{
        "id":"revue", "agent":"claude", "systemPromptMode":"replace",
        "triggers":{
          "matin":{"type":"schedule","prompt":"Réveil cron","preCheck":{"type":"fileExists","path":"ready"}},
          "entree":{"type":"event","prompt":"Réveil événement"}
        }
    }"#).unwrap();
    let wake = |trigger| {
        let mut c = a.command();
        c.args(["bot", "wake", "--dir"])
            .arg(&a.bot)
            .args(["--trigger", trigger, "--json"]);
        c
    };
    let parse = |s: String| serde_json::from_str::<Value>(&s).unwrap();
    assert_eq!(
        parse(succeeded(wake("matin").output().unwrap()))["status"],
        "skipped"
    );
    assert!(!a.bot.join("state.json").exists());
    assert!(!a.temp.path().join("observed.flag").exists());
    fs::write(a.bot.join("ready"), "").unwrap();
    let scheduled = wake("matin").output().unwrap();
    assert!(scheduled.stderr.is_empty());
    assert_eq!(parse(succeeded(scheduled))["status"], "succeeded");
    assert_eq!(a.observed("flag"), "--system-prompt-file");
    assert!(
        a.observed("prompt")
            .contains("Ce dossier est ton espace de travail")
    );
    assert_eq!(a.observed("input"), "Réveil cron");
    let state = a.state();
    failed(wake("entree").output().unwrap(), "--event-id");
    failed(
        wake("matin").args(["--event-id", "abc"]).output().unwrap(),
        "--event-id",
    );
    let event = wake("entree").args(["--event-id", "abc"]).output().unwrap();
    assert!(String::from_utf8_lossy(&event.stderr).contains("profil partagé"));
    let first = parse(succeeded(event));
    assert_eq!(first["status"], "succeeded");
    let replay = parse(succeeded(
        wake("entree").args(["--event-id", "abc"]).output().unwrap(),
    ));
    assert_eq!(replay["status"], "duplicate");
    assert_eq!(replay["run_id"], first["id"]);
    assert_eq!(a.state(), state);
    assert_eq!(a.runs().len(), 3);
    let status = parse(succeeded(
        a.command()
            .args(["bot", "status", "--json", "--dir"])
            .arg(&a.bot)
            .output()
            .unwrap(),
    ));
    assert_eq!(status["status"], "idle");
    assert_eq!(status["session_id"], state["session_id"]);
    assert_eq!(status["systemPromptMode"], "replace");
    let history = parse(succeeded(
        a.command()
            .args(["bot", "history", "--json", "--limit", "1", "--dir"])
            .arg(&a.bot)
            .output()
            .unwrap(),
    ));
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["id"], first["id"]);
}

#[test]
fn precheck_errors_are_logged_and_event_failures_can_be_retried() {
    let a = TestBot::new();
    succeeded(a.run().output().unwrap());
    fs::write(a.bot.join("bot.json"), r#"{
        "id":"revue", "agent":"claude",
        "triggers":{
          "blocked":{"type":"schedule","prompt":"x","preCheck":{"type":"fileExists","path":"../outside"}},
          "retry":{"type":"event","prompt":"x","preCheck":{"type":"todoOpen"}}
        }
    }"#).unwrap();
    let wake = |trigger| {
        let mut c = a.command();
        c.args(["bot", "wake", "--dir"])
            .arg(&a.bot)
            .args(["--trigger", trigger, "--json"]);
        c
    };
    let bad = wake("blocked").output().unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stdout).contains("precheck_error"));
    let bad = wake("retry")
        .args(["--event-id", "abc"])
        .env("TEST_FAILURE", "1")
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stdout).contains("failed"));
    let result = succeeded(wake("retry").args(["--event-id", "abc"]).output().unwrap());
    assert!(result.contains("succeeded"));
    assert_eq!(a.runs().len(), 4);
}

#[test]
fn notifications_report_terminal_runs_without_agent_text() {
    let a = TestBot::new();
    fs::write(
        a.bot.join("bot.json"),
        r#"{
      "id":"revue", "agent":"claude",
      "triggers":{"matin":{"type":"schedule","prompt":"Ne pas transmettre ce prompt"}}
    }"#,
    )
    .unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/wake-and-notify.sh");
    let notifier = a.temp.path().join("notifier");
    fs::write(
        &notifier,
        "#!/bin/sh\ncat > \"$TEST_OBSERVED.notification\"\n",
    )
    .unwrap();
    fs::set_permissions(&notifier, fs::Permissions::from_mode(0o700)).unwrap();
    let invoke = |fail| {
        let path = env::var_os("PATH").unwrap_or_default();
        let path = env::join_paths(
            std::iter::once(a.temp.path().to_path_buf()).chain(env::split_paths(&path)),
        )
        .unwrap();
        Command::new("sh")
            .arg(&script)
            .args(["--db"])
            .arg(&a.db)
            .arg("--dir")
            .arg(&a.bot)
            .args(["--trigger", "matin"])
            .env("PATH", path)
            .env("BOTINUUM_BIN", env!("CARGO_BIN_EXE_botinuum"))
            .env("BOTINUUM_NOTIFY", &notifier)
            .env("TEST_OBSERVED", a.temp.path().join("observed"))
            .env("TEST_BIN", env!("CARGO_BIN_EXE_botinuum"))
            .env("TEST_DB", &a.db)
            .env("TEST_FAILURE", fail)
            .output()
            .unwrap()
    };
    succeeded(invoke("0"));
    let notice = a.observed("notification");
    assert!(!notice.contains("Ne pas transmettre"));
    assert!(!notice.contains("Réponse simulée"));
    assert_eq!(
        serde_json::from_str::<Value>(&notice).unwrap()["status"],
        "succeeded"
    );
    assert!(!invoke("1").status.success());
    assert_eq!(
        serde_json::from_str::<Value>(&a.observed("notification")).unwrap()["status"],
        "failed"
    );
}

#[test]
fn discovery_reports_a_locked_bot_and_ignores_unrelated_folders() {
    let a = TestBot::new();
    fs::create_dir(a.temp.path().join("autre dossier")).unwrap();
    let invalid = a.temp.path().join("bot invalide");
    fs::create_dir(&invalid).unwrap();
    fs::write(invalid.join("bot.json"), "oops").unwrap();
    let lock = fs::OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(a.bot.join(".run.lock"))
        .unwrap();
    FileExt::try_lock_exclusive(&lock).unwrap();
    let out = succeeded(
        a.command()
            .args(["bot", "list", "--json", "--root"])
            .arg(a.temp.path())
            .output()
            .unwrap(),
    );
    let bots: Vec<Value> = serde_json::from_str(&out).unwrap();
    assert_eq!(bots.len(), 2);
    assert!(bots.iter().any(|b| b["status"] == "invalid"));
    assert!(
        bots.iter()
            .any(|b| b["status"] == "running" && b["id"] == "revue")
    );
}

#[test]
fn event_data_is_delimited_and_never_added_to_run_reports() {
    let a = TestBot::new();
    fs::write(
        a.bot.join("bot.json"),
        r#"{
      "id":"revue", "agent":"claude",
      "triggers":{"pr":{"type":"event","prompt":"Prépare une relecture"}}
    }"#,
    )
    .unwrap();
    let data = a.temp.path().join("event.json");
    fs::write(
        &data,
        r#"{"number":42,"url":"https://git.example.test/org/repo/pull/42"}"#,
    )
    .unwrap();
    let run = || {
        let mut c = a.command();
        c.args(["bot", "wake", "--dir"])
            .arg(&a.bot)
            .args(["--trigger", "pr", "--event-id", "gh-42", "--event-data"])
            .arg(&data)
            .arg("--json");
        c
    };
    fs::write(&data, "[42]").unwrap();
    failed(run().output().unwrap(), "objet JSON");
    assert!(a.runs().is_empty());
    fs::write(
        &data,
        r#"{"number":42,"url":"https://git.example.test/org/repo/pull/42"}"#,
    )
    .unwrap();
    let out = succeeded(run().output().unwrap());
    assert!(!out.contains("git.example.test"));
    assert!(a.observed("input").contains("Données de l’événement"));
    assert!(
        a.observed("input")
            .contains("git.example.test/org/repo/pull/42")
    );
    assert!(!a.runs()[0].to_string().contains("git.example.test"));
}
