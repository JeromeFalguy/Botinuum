#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

fn command(root: &Path) -> Command {
    let path = env::join_paths(
        std::iter::once(root.to_path_buf()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
    cmd.env("HOME", root)
        .env("PATH", path)
        .env("CLAUDE_CONFIG_DIR", root.join(".claude"))
        .env("CODEX_HOME", root.join(".codex"));
    cmd
}

fn bot_cmd(root: &Path, bot: &Path, args: &[&str]) -> Output {
    command(root)
        .arg("bot")
        .args(args)
        .arg("--dir")
        .arg(bot)
        .output()
        .unwrap()
}

fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn write_exec(path: PathBuf, script: &str) {
    fs::write(&path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn guided_create_only_writes_an_explicitly_confirmed_edited_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("reviewer");
    let draft = success(bot_cmd(
        root,
        &bot,
        &[
            "create",
            "--id",
            "reviewer",
            "--mission",
            "Trier mes MRs à relire",
        ],
    ));
    assert!(draft.contains("Trier mes MRs à relire"));
    assert!(!bot.exists());
    let path = root.join("draft.md");
    let approved = format!("{draft}\nNe jamais approuver une MR automatiquement.\n");
    fs::write(&path, &approved).unwrap();
    let args = [
        "create",
        "--id",
        "reviewer",
        "--draft",
        path.to_str().unwrap(),
    ];
    assert_eq!(success(bot_cmd(root, &bot, &args)), approved);
    assert!(!bot.exists());
    let mut applied = args.to_vec();
    applied.push("--apply");
    success(bot_cmd(root, &bot, &applied));
    assert_eq!(fs::read_to_string(bot.join("SOUL.md")).unwrap(), approved);
    assert!(bot.join("AGENTS.md").exists());
    assert!(!bot.join("state.json").exists());
    assert!(!bot_cmd(root, &bot, &applied).status.success());
    assert_eq!(fs::read_to_string(bot.join("SOUL.md")).unwrap(), approved);
    let other = root.join("other");
    assert!(
        !bot_cmd(
            root,
            &other,
            &["create", "--id", "other", "--mission", "Role", "--apply"]
        )
        .status
        .success()
    );
    assert!(!other.exists());
}

#[test]
fn model_settings_are_validated_and_preserve_unrelated_config() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("bot");
    success(bot_cmd(root, &bot, &["init", "--id", "demo"]));
    let path = bot.join("bot.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["triggers"] = json!({"check":{"type":"schedule","prompt":"Salut"}});
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    success(bot_cmd(
        root,
        &bot,
        &[
            "configure",
            "--model",
            "claude-sonnet-4-6",
            "--reasoning-effort",
            "high",
        ],
    ));
    let set: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(set["model"], "claude-sonnet-4-6");
    assert_eq!(set["reasoningEffort"], "high");
    assert_eq!(set["triggers"], value["triggers"]);
    let old = fs::read(&path).unwrap();
    assert!(
        !bot_cmd(root, &bot, &["configure", "--reasoning-effort", "invalid"])
            .status
            .success()
    );
    assert_eq!(fs::read(&path).unwrap(), old);
    success(bot_cmd(
        root,
        &bot,
        &["configure", "--clear-model", "--clear-reasoning-effort"],
    ));
    let cleared: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(cleared.get("model").is_none());
    assert!(cleared.get("reasoningEffort").is_none());
    assert_eq!(cleared["triggers"], value["triggers"]);
}

#[test]
fn claude_model_and_effort_flags_apply_on_start_resume_and_native_open() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("bot");
    write_exec(
        root.join("claude"),
        r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
printf '%s\n' "$@" > observed-args
id=
p=no
while [ $# -gt 0 ]; do
  case "$1" in
    --resume|--session-id) id=$2; shift 2 ;;
    --print) p=yes; shift ;;
    *) shift ;;
  esac
done
if [ "$p" = yes ]; then
  cat >/dev/null
  printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
fi
"#,
    );
    success(bot_cmd(root, &bot, &["init", "--id", "demo"]));
    success(bot_cmd(
        root,
        &bot,
        &[
            "configure",
            "--model",
            "sonnet",
            "--reasoning-effort",
            "medium",
        ],
    ));
    success(bot_cmd(root, &bot, &["run", "--prompt", "first"]));
    let observed = bot.join("observed-args");
    assert!(
        fs::read_to_string(&observed)
            .unwrap()
            .contains("--model\nsonnet\n--effort\nmedium\n")
    );
    let state = fs::read(bot.join("state.json")).unwrap();
    success(bot_cmd(
        root,
        &bot,
        &["configure", "--model", "opus", "--reasoning-effort", "high"],
    ));
    for args in [&["run", "--prompt", "second"][..], &["chat", "open"][..]] {
        success(bot_cmd(root, &bot, args));
        let flags = fs::read_to_string(&observed).unwrap();
        assert!(flags.contains("--resume\n"));
        assert!(flags.contains("--model\nopus\n--effort\nhigh\n"));
        assert_eq!(state, fs::read(bot.join("state.json")).unwrap());
    }
}

#[test]
fn codex_model_and_effort_apply_to_app_server_and_native_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("bot");
    write_exec(
        root.join("codex"),
        r#"#!/bin/sh
set -eu
if [ "$*" = "mcp list --json" ]; then echo '[]'; exit 0; fi
if [ "$*" = "resume --help" ]; then echo '--no-daemon'; exit; fi
if [ "$1" = resume ]; then printf '%s\n' "$@" > observed-args; exit; fi
id=12345678-9abc-4def-8123-456789abcdef
while IFS= read -r line; do
 case "$line" in
   *'"method":"initialize"'*) echo '{"id":1,"result":{}}';;
   *'"method":"initialized"'*) ;;
   *'"method":"thread/start"'*|*'"method":"thread/resume"'*)
     printf '%s\n' "$line" > observed-thread
     printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id";;
   *'"method":"turn/start"'*)
     printf '%s\n' "$line" > observed-turn
     echo '{"id":3,"result":{"turn":{"id":"turn-1"}}}'
     printf '{"method":"item/completed","params":{"threadId":"%s","item":{"type":"agentMessage","text":"ok"},"turnId":"turn-1"}}\n' "$id"
     printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"turn-1","status":"completed"}}}\n' "$id"
     exit ;;
   *) exit 23;;
 esac
done
"#,
    );
    success(bot_cmd(
        root,
        &bot,
        &["init", "--id", "demo", "--agent", "codex"],
    ));
    for (model, effort) in [("gpt-5.3-codex", "low"), ("gpt-5.2-codex", "high")] {
        success(bot_cmd(
            root,
            &bot,
            &["configure", "--model", model, "--reasoning-effort", effort],
        ));
        success(bot_cmd(root, &bot, &["run", "--prompt", "turn"]));
        let thread: Value =
            serde_json::from_slice(&fs::read(bot.join("observed-thread")).unwrap()).unwrap();
        let turn: Value =
            serde_json::from_slice(&fs::read(bot.join("observed-turn")).unwrap()).unwrap();
        assert_eq!(thread["params"]["model"], model);
        assert_eq!(thread["params"]["config"]["model_reasoning_effort"], effort);
        assert_eq!(turn["params"]["model"], model);
        assert_eq!(turn["params"]["effort"], effort);
        success(bot_cmd(root, &bot, &["chat", "open"]));
        let flags = fs::read_to_string(bot.join("observed-args")).unwrap();
        assert!(flags.contains(&format!("--model\n{model}\n")));
        assert!(flags.contains(&format!("model_reasoning_effort=\"{effort}\"")));
    }
}

#[test]
fn assisted_preview_is_opt_in_ephemeral_and_toolless() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("reviewer");
    write_exec(
        root.join("claude"),
        r##"#!/bin/sh
set -eu
[ "$ANTHROPIC_API_KEY" = fixture-only ]
[ -z "${INHERITED_SECRET:-}" ]
[ "$PWD" = "$HOME" ]
[ "$CLAUDE_CONFIG_DIR" = "$HOME/.claude" ]
[ ! -e "$HOME/CLAUDE.md" ]
[ "$1" = --bare ]
test -z "$(printf '%s\n' "$@" | grep fixture-only || true)"
for flag in --no-session-persistence --tools --disable-slash-commands --strict-mcp-config --setting-sources; do
  printf '%s\n' "$@" | grep -Fx -- "$flag" >/dev/null
done
cat | grep 'Trier mes MRs' >/dev/null
printf '{"type":"result","is_error":false,"result":"# Mission approuvable"}\n'
"##,
    );
    fs::write(root.join("CLAUDE.md"), "NE PAS CHARGER").unwrap();
    let out = command(root)
        .env("INHERITED_SECRET", "not-forwarded")
        .env("ANTHROPIC_API_KEY", "fixture-only")
        .args([
            "bot",
            "create",
            "--id",
            "reviewer",
            "--mission",
            "Trier mes MRs",
            "--assist-claude",
            "--dir",
        ])
        .arg(&bot)
        .output()
        .unwrap();
    assert_eq!(success(out), "# Mission approuvable\n");
    assert!(!bot.exists());
    let out = command(root)
        .env_remove("ANTHROPIC_API_KEY")
        .args([
            "bot",
            "create",
            "--id",
            "reviewer",
            "--mission",
            "Trier",
            "--assist-claude",
            "--dir",
        ])
        .arg(&bot)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("ANTHROPIC_API_KEY"));
    assert!(!bot.exists());
}

#[test]
fn configure_rejects_an_oversized_result_without_breaking_the_current_bot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("bot");
    success(bot_cmd(root, &bot, &["init", "--id", "demo"]));
    let path = bot.join("bot.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["triggers"] = json!({"check":{"type":"schedule","prompt":""}});
    let header = serde_json::to_vec(&value).unwrap().len();
    value["triggers"]["check"]["prompt"] = json!("x".repeat(65_536 - header));
    let compact = serde_json::to_vec(&value).unwrap();
    assert_eq!(compact.len(), 65_536);
    fs::write(&path, &compact).unwrap();
    let result = bot_cmd(root, &bot, &["configure", "--model", "sonnet"]);
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("64 Kio"));
    assert_eq!(fs::read(&path).unwrap(), compact);
    success(bot_cmd(root, &bot, &["status", "--json"]));
}

#[test]
fn guided_creation_preserves_windows_crlf_in_a_reviewed_draft() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("win-bot");
    let draft = root.join("draft.md");
    let text = "# Mission\r\n\r\nTexte validé sous Windows.\r\n";
    fs::write(&draft, text).unwrap();
    success(bot_cmd(
        root,
        &bot,
        &[
            "create",
            "--id",
            "win",
            "--draft",
            draft.to_str().unwrap(),
            "--apply",
        ],
    ));
    assert_eq!(fs::read_to_string(bot.join("SOUL.md")).unwrap(), text);
}
