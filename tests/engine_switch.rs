#![cfg(unix)]

use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const CLAUDE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
mode=
id=
prompt=
while [ $# -gt 0 ]; do
 case "$1" in
  --session-id|--resume) mode=$1; id=$2; shift 2 ;;
  --append-system-prompt-file|--system-prompt-file) prompt=$2; shift 2 ;;
  --print|--strict-mcp-config) shift ;;
  *) shift 2 ;;
 esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
if [ "$mode" = --resume ]; then
 test -f "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
fi
cat "$prompt" > observed-claude-preamble
cat >> "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

const CODEX: &str = r#"#!/bin/sh
set -eu
id=12345678-9abc-4def-8123-456789abcdef
if [ "$*" = "mcp list --json" ]; then echo '[]'; exit 0; fi
if [ "$*" = "resume --help" ]; then echo --no-daemon; exit 0; fi
if [ "$1" = resume ]; then
  printf '%s\n' "$@" > observed-codex-native
  exit
fi
test "$1" = app-server
while IFS= read -r line; do
 case "$line" in
   *'"method":"initialize"'*) echo '{"id":1,"result":{}}' ;;
   *'"method":"initialized"'*) ;;
   *'"method":"thread/start"'*) echo '{"id":2,"result":{"thread":{"id":"12345678-9abc-4def-8123-456789abcdef","ephemeral":false}}}' ;;
   *'"method":"thread/resume"'*) printf '%s\n' "$line" > observed-codex-resume; echo '{"id":2,"result":{"thread":{"id":"12345678-9abc-4def-8123-456789abcdef"}}}' ;;
   *'"method":"thread/name/set"'*) echo '{"id":3,"result":{}}' ;;
   *'"method":"turn/start"'*) printf '%s\n' "$line" > observed-codex-turn
      echo '{"id":3,"result":{"turn":{"id":"turn-1"}}}'
      printf '{"method":"item/completed","params":{"threadId":"%s","turnId":"turn-1","item":{"type":"agentMessage","text":"ok"}}}\n' "$id"
      printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"turn-1","status":"completed"}}}\n' "$id"
      exit ;;
   *) exit 99 ;;
 esac
done
"#;

struct Case {
    temp: TempDir,
    bot: PathBuf,
    handoff: PathBuf,
}
impl Case {
    fn new(agent: &str, profile: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let bot = temp.path().join("bot");
        let handoff = temp.path().join("handoff.json");
        for (engine, body) in [("claude", CLAUDE), ("codex", CODEX)] {
            let path = temp.path().join(engine);
            fs::write(&path, body).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let case = Self { temp, bot, handoff };
        case.ok(&[
            "init",
            "--id",
            "sample",
            "--agent",
            agent,
            "--profile",
            profile,
            "--no-protect-control",
        ]);
        case
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        cmd.env(
            "PATH",
            env::join_paths(
                std::iter::once(self.temp.path().to_owned())
                    .chain(env::split_paths(&env::var_os("PATH").unwrap())),
            )
            .unwrap(),
        );
        cmd.env("HOME", self.temp.path())
            .env("XDG_STATE_HOME", self.temp.path().join("xdg"))
            .env("CLAUDE_CONFIG_DIR", self.temp.path().join("shared-claude"));
        cmd.arg("bot").args(args).arg("--dir").arg(&self.bot);
        cmd
    }
    fn ok(&self, args: &[&str]) -> String {
        ok(self.cmd(args).output().unwrap())
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }
    fn config(&self) -> Value {
        read_json(&self.bot.join("bot.json"))
    }
    fn write_handoff(&self, value: Value) {
        fs::write(&self.handoff, serde_json::to_string(&value).unwrap()).unwrap();
    }
    fn apply(&self, to: &str, from: &str) -> Value {
        let preview = self.preview(to);
        self.json(&[
            "switch-engine",
            "--to",
            to,
            "--handoff-file",
            self.handoff.to_str().unwrap(),
            "--apply",
            "--expect",
            from,
            "--expect-revision",
            preview["revision"].as_str().unwrap(),
        ])
    }
    fn preview(&self, to: &str) -> Value {
        self.json(&[
            "switch-engine",
            "--to",
            to,
            "--handoff-file",
            self.handoff.to_str().unwrap(),
        ])
    }
}
fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn err(out: Output, msg: &str) {
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(msg),
        "{out:?}"
    );
}

#[test]
fn roundtrip_preserves_native_sessions_per_thread_and_todo() {
    let c = Case::new("claude", "shared");
    c.ok(&["run", "--prompt", "source"]);
    c.ok(&["chat", "new", "--name", "audit"]);
    c.ok(&["run", "--thread", "audit", "--prompt", "audit source"]);
    c.ok(&["chat", "archive", "--thread", "audit"]);
    let main = read_json(&c.bot.join("state.json"));
    let audit = read_json(&c.bot.join("chats/audit/state.json"));
    let original_config = c.config();
    c.write_handoff(json!({"main":"MAIN_HANDOFF"}));
    let preview = c.preview("codex");
    assert_eq!(preview["status"], "preview");
    assert_eq!(preview["missingHandoffs"], json!(["audit"]));
    assert_eq!(c.config(), original_config);
    err(
        c.cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--handoff-file",
            c.handoff.to_str().unwrap(),
            "--apply",
            "--expect",
            "claude",
        ])
        .output()
        .unwrap(),
        "Résumés",
    );
    assert_eq!(c.config(), original_config);
    c.write_handoff(json!({"main":"MAIN_HANDOFF", "audit":"AUDIT_HANDOFF"}));
    let preview = c.preview("codex");
    assert_eq!(
        preview["switch"]["threads"]["audit"]["sourceSession"],
        audit["session_id"]
    );
    assert_eq!(preview["switch"]["threads"]["audit"]["archived"], true);
    let anchor = preview["todoDb"].clone();
    assert_eq!(c.apply("codex", "claude")["todoDb"], anchor);
    assert_eq!(c.config()["agent"], "codex");
    assert_eq!(read_json(&c.bot.join("state.json")), main);
    assert_eq!(read_json(&c.bot.join("chats/audit/state.json")), audit);

    c.ok(&["run", "--prompt", "new engine"]);
    let turn = fs::read_to_string(c.bot.join("observed-codex-turn")).unwrap();
    assert!(turn.contains("MAIN_HANDOFF"));
    assert!(!turn.contains("AUDIT_HANDOFF"));
    assert!(turn.contains("bot-items/items.sqlite"));
    let codex = read_json(&c.bot.join("state-codex.json"));
    assert_ne!(main["session_id"], codex["session_id"]);
    assert_eq!(
        c.json(&["status", "--json"])["session_id"],
        codex["session_id"]
    );
    let list = c.json(&["chat", "list", "--json"]);
    assert_eq!(list[0]["engine_sessions"]["claude"], main["session_id"]);
    assert_eq!(list[0]["engine_sessions"]["codex"], codex["session_id"]);
    assert_eq!(list[1]["archived"], true);
    c.ok(&["chat", "reopen", "--thread", "audit"]);
    c.ok(&["chat", "open", "--thread", "audit"]);
    let doc = fs::read_to_string(c.bot.join("AGENTS.override.md")).unwrap();
    assert!(doc.contains("AUDIT_HANDOFF"));
    assert!(!doc.contains("MAIN_HANDOFF"));

    c.write_handoff(json!({"main":"BACK_MAIN", "audit":"BACK_AUDIT"}));
    c.apply("claude", "codex");
    c.ok(&["run", "--prompt", "resume old"]);
    let preamble = fs::read_to_string(c.bot.join("observed-claude-preamble")).unwrap();
    assert!(preamble.contains("BACK_MAIN"));
    assert!(!preamble.contains("BACK_AUDIT"));
    assert_eq!(read_json(&c.bot.join("state.json")), main);
    assert_eq!(read_json(&c.bot.join("state-codex.json")), codex);
    assert_eq!(c.config()["engineSwitch"]["todoDb"], anchor);

    c.write_handoff(json!({"main":"AGAIN_MAIN", "audit":"AGAIN_AUDIT"}));
    c.apply("codex", "claude");
    c.ok(&["run", "--prompt", "resume codex"]);
    assert!(c.bot.join("observed-codex-resume").exists());
    assert_eq!(read_json(&c.bot.join("state-codex.json")), codex);
    let history = c.json(&["history", "--json"]);
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["agent"] == "claude")
    );
    assert!(
        history
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["agent"] == "codex")
    );
    assert_eq!(fs::read_dir(c.bot.join("switches")).unwrap().count(), 3);
}
#[test]
fn dedicated_target_files_and_network_choice_are_preserved() {
    let c = Case::new("codex", "dedicated");
    let mut config = c.config();
    config["codexNetworkAccess"] = json!(false);
    fs::write(c.bot.join("bot.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    c.write_handoff(json!({}));
    c.preview("claude");
    assert!(!c.bot.join("profile/.claude").exists());
    assert!(!c.bot.join("CLAUDE.md").exists());
    c.apply("claude", "codex");
    assert!(c.bot.join("profile/.claude").is_dir());
    assert!(c.bot.join("profile/.codex").is_dir());
    assert_eq!(
        fs::read_to_string(c.bot.join("CLAUDE.md")).unwrap(),
        "@AGENTS.md\n"
    );
    assert_eq!(read_json(&c.bot.join("mcp.json")), json!({"mcpServers":{}}));
    assert!(c.config().get("codexNetworkAccess").is_none());
    let preview = c.preview("codex");
    assert_eq!(preview["switch"]["targetCodexNetworkAccess"], false);
    c.apply("codex", "claude");
    assert_eq!(c.config()["codexNetworkAccess"], false);
}
#[test]
fn busy_pending_wrong_expect_and_unknown_handoffs_refuse_switch() {
    let c = Case::new("claude", "shared");
    c.write_handoff(json!({}));
    let before = c.config();
    err(
        c.cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--apply",
            "--expect",
            "codex",
        ])
        .output()
        .unwrap(),
        "source",
    );
    let lock = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(c.bot.join(".run.lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    err(
        c.cmd(&["switch-engine", "--to", "codex"]).output().unwrap(),
        "déjà en cours",
    );
    assert_eq!(
        c.json(&["chat", "send", "--prompt", "pending", "--json"])["status"],
        "queued"
    );
    drop(lock);
    err(
        c.cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--apply",
            "--expect",
            "claude",
        ])
        .output()
        .unwrap(),
        "attente",
    );
    c.ok(&["chat", "drain"]);
    c.write_handoff(json!({"main":"resume", "unknown":"oops"}));
    err(
        c.cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--handoff-file",
            c.handoff.to_str().unwrap(),
        ])
        .output()
        .unwrap(),
        "inconnus",
    );
    assert_eq!(c.config(), before);
}
#[test]
fn direct_agent_edit_stale_slot_and_symlink_are_refused() {
    let c = Case::new("claude", "shared");
    c.write_handoff(json!({}));
    fs::write(c.bot.join("state-codex.json"), "{}").unwrap();
    err(
        c.cmd(&["switch-engine", "--to", "codex"]).output().unwrap(),
        "inattendu",
    );
    fs::remove_file(c.bot.join("state-codex.json")).unwrap();
    let outside = c.temp.path().join("outside");
    fs::write(&outside, "unchanged").unwrap();
    std::os::unix::fs::symlink(&outside, c.bot.join("state-codex.json")).unwrap();
    err(
        c.cmd(&["switch-engine", "--to", "codex"]).output().unwrap(),
        "ordinaire",
    );
    assert_eq!(fs::read_to_string(&outside).unwrap(), "unchanged");
    fs::remove_file(c.bot.join("state-codex.json")).unwrap();
    c.apply("codex", "claude");
    let mut config = c.config();
    config["agent"] = json!("claude");
    fs::write(c.bot.join("bot.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    err(
        c.cmd(&["status", "--json"]).output().unwrap(),
        "engineSwitch",
    );
}

#[test]
fn anchored_custom_todo_and_manifest_integrity() {
    let c = Case::new("claude", "shared");
    let db = c.temp.path().join("custom.sqlite");
    let binary = env!("CARGO_BIN_EXE_botinuum");
    let created: Value = serde_json::from_str(&ok(Command::new(binary)
        .arg("--db")
        .arg(&db)
        .args([
            "--bot", "sample", "add", "--key", "keep", "--title", "Keep me", "--json",
        ])
        .output()
        .unwrap()))
    .unwrap();
    c.write_handoff(json!({}));
    let preview: Value = serde_json::from_str(&ok(c
        .cmd(&["switch-engine", "--to", "codex"])
        .arg("--db")
        .arg(&db)
        .output()
        .unwrap()))
    .unwrap();
    let switch = c
        .cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--apply",
            "--expect",
            "claude",
            "--expect-revision",
            preview["revision"].as_str().unwrap(),
        ])
        .arg("--db")
        .arg(&db)
        .output()
        .unwrap();
    let result: Value = serde_json::from_str(&ok(switch)).unwrap();
    assert_eq!(result["todoDb"], db.to_str().unwrap());
    assert_eq!(c.config()["engineSwitch"]["todoDb"], db.to_str().unwrap());
    err(
        c.cmd(&["run", "--prompt", "reject"])
            .arg("--db")
            .arg(c.temp.path().join("different.sqlite"))
            .output()
            .unwrap(),
        "ancrée",
    );
    c.ok(&["run", "--prompt", "keep todo"]);
    let turn = fs::read_to_string(c.bot.join("observed-codex-turn")).unwrap();
    assert!(turn.contains(db.to_str().unwrap()));
    let listed: Value = serde_json::from_str(&ok(Command::new(binary)
        .arg("--db")
        .arg(&db)
        .args(["--bot", "sample", "list", "--json"])
        .output()
        .unwrap()))
    .unwrap();
    assert_eq!(listed[0]["id"], created["id"]);
    let mut config = c.config();
    config["engineSwitch"]["todoDb"] = json!(c.temp.path().join("tampered.sqlite"));
    fs::write(c.bot.join("bot.json"), serde_json::to_vec(&config).unwrap()).unwrap();
    err(c.cmd(&["status", "--json"]).output().unwrap(), "incohérent");
}

#[test]
fn protected_switch_creates_only_the_target_profile_and_preserves_controls() {
    let temp = tempfile::tempdir().unwrap();
    let bot = temp.path().join("bot");
    let binary = env!("CARGO_BIN_EXE_botinuum");
    ok(Command::new(binary)
        .args([
            "bot",
            "init",
            "--agent",
            "codex",
            "--id",
            "sample",
            "--profile",
            "dedicated",
            "--dir",
        ])
        .arg(&bot)
        .output()
        .unwrap());
    let before = fs::read(bot.join("SOUL.md")).unwrap();
    let switch = || {
        let preview: Value = serde_json::from_str(&ok(Command::new(binary)
            .args(["bot", "switch-engine", "--to", "claude", "--dir"])
            .arg(&bot)
            .output()
            .unwrap()))
        .unwrap();
        let mut cmd = Command::new(binary);
        cmd.args([
            "bot",
            "switch-engine",
            "--to",
            "claude",
            "--apply",
            "--expect",
            "codex",
            "--expect-revision",
            preview["revision"].as_str().unwrap(),
            "--dir",
        ])
        .arg(&bot);
        cmd
    };
    let outside = temp.path().join("outside");
    fs::write(&outside, "unchanged").unwrap();
    std::os::unix::fs::symlink(&outside, bot.join("work/CLAUDE.md")).unwrap();
    err(switch().output().unwrap(), "ordinaire");
    assert_eq!(read_json(&bot.join("bot.json"))["agent"], "codex");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "unchanged");
    fs::remove_file(bot.join("work/CLAUDE.md")).unwrap();
    ok(switch().output().unwrap());
    let config = read_json(&bot.join("bot.json"));
    assert_eq!(config["agent"], "claude");
    assert_eq!(config["profile"], "dedicated");
    assert_eq!(config["protectControl"], true);
    assert_eq!(
        config["engineSwitch"]["todoDb"],
        bot.join("work/items.sqlite").to_str().unwrap()
    );
    assert!(bot.join("profile/.claude").is_dir());
    assert_eq!(
        fs::read_to_string(bot.join("work/CLAUDE.md")).unwrap(),
        "@../AGENTS.md\n"
    );
    assert!(!bot.join("CLAUDE.md").exists());
    assert_eq!(fs::read(bot.join("SOUL.md")).unwrap(), before);
}

#[test]
#[cfg(target_os = "linux")]
fn protected_codex_wake_preserves_inactive_claude_profile_files() {
    let temp = tempfile::tempdir().unwrap();
    let bot = temp.path().join("bot");
    let handoff = temp.path().join("handoff.json");
    let executable = temp.path().join("codex");
    let fixture = CODEX.replace(
        "test \"$1\" = app-server",
        r#"
[ "$*" != 'mcp list --json' ] || { echo '[]'; exit 0; }
test "$1" = app-server
if (printf changed > "$HOME/.claude/projects/old.jsonl") 2>/dev/null; then exit 90; fi
if (printf changed > "$HOME/.claude.json") 2>/dev/null; then exit 91; fi
touch "$CODEX_HOME/engine-writable"
touch "$XDG_CACHE_HOME/engine-cache"
"#,
    );
    fs::write(&executable, fixture).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let c = Case { temp, bot, handoff };
    c.ok(&[
        "init",
        "--agent",
        "claude",
        "--id",
        "sample",
        "--profile",
        "dedicated",
    ]);
    let old = c.bot.join("profile/.claude/projects/old.jsonl");
    let settings = c.bot.join("profile/.claude.json");
    fs::create_dir(old.parent().unwrap()).unwrap();
    fs::write(&old, "previous transcript").unwrap();
    fs::write(&settings, "previous settings").unwrap();
    c.write_handoff(json!({}));
    c.apply("codex", "claude");
    let result = c.cmd(&["run", "--prompt", "test"]).output().unwrap();
    if !result.status.success()
        && String::from_utf8_lossy(&result.stderr).contains("Protection Landlock indisponible")
    {
        assert_ne!(env::var("BOTINUUM_REQUIRE_LANDLOCK").as_deref(), Ok("1"));
        return;
    }
    ok(result);
    assert_eq!(fs::read_to_string(old).unwrap(), "previous transcript");
    assert_eq!(fs::read_to_string(settings).unwrap(), "previous settings");
    assert!(c.bot.join("profile/.codex/engine-writable").is_file());
    assert!(c.bot.join("profile/.cache/engine-cache").is_file());
}

#[test]
fn switch_requires_the_exact_preview_and_rejects_stale_handoff() {
    let c = Case::new("claude", "shared");
    c.ok(&["run", "--prompt", "first turn"]);
    c.write_handoff(json!({"main":"reviewed handoff"}));
    let first = c.preview("codex");
    let apply = |revision: &Value| {
        c.cmd(&[
            "switch-engine",
            "--to",
            "codex",
            "--handoff-file",
            c.handoff.to_str().unwrap(),
            "--apply",
            "--expect",
            "claude",
            "--expect-revision",
            revision.as_str().unwrap(),
        ])
        .output()
        .unwrap()
    };
    // Same native UUID, a later turn nonetheless invalidates the snapshot.
    let old_id = read_json(&c.bot.join("state.json"))["session_id"].clone();
    c.ok(&["run", "--prompt", "new work"]);
    assert_eq!(read_json(&c.bot.join("state.json"))["session_id"], old_id);
    err(apply(&first["revision"]), "aperçu a changé");
    assert_eq!(c.config()["agent"], "claude");
    let second = c.preview("codex");
    c.write_handoff(json!({"main":"edited after approval"}));
    err(apply(&second["revision"]), "aperçu a changé");
    assert_eq!(c.config()["agent"], "claude");
    let third = c.preview("codex");
    c.ok(&["chat", "new", "--name", "extra"]);
    err(apply(&third["revision"]), "aperçu a changé");
    let fourth = c.preview("codex");
    assert_eq!(c.preview("codex")["revision"], fourth["revision"]);
    ok(apply(&fourth["revision"]));
    assert_eq!(c.config()["agent"], "codex");
}
