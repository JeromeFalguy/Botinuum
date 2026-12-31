#![cfg(unix)]

use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

const CLAUDE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
mode=
id=
print=no
strict=no
snapshot=
promptflag=
promptfile=
mcp=
allowed=
permission=
settings=
while [ $# -gt 0 ]; do
    case "$1" in
      --print) print=yes; shift ;;
      --output-format) test "$2" = json; shift 2 ;;
      --session-id|--resume) mode=$1; id=$2; shift 2 ;;
      --permission-mode) permission=$2; shift 2 ;;
      --system-prompt-snapshot) snapshot=$2; shift 2 ;;
      --append-system-prompt-file|--system-prompt-file) promptflag=$1; promptfile=$2; shift 2 ;;
      --mcp-config) mcp=$2; shift 2 ;;
      --strict-mcp-config) strict=yes; shift ;;
      --allowedTools) allowed=$2; shift 2 ;;
      --setting-sources) test "$2" = user; shift 2 ;;
      --settings) test -f "$2"; settings=$2; shift 2 ;;
      *) echo "Unexpected argument: $1" >&2; exit 97 ;;
    esac
done
test "$snapshot" = off
if [ "$print" = no ]; then
    test -z "$permission"
    grep -q '"PermissionRequest"' "$settings"
    if [ "$PWD" = "$(dirname "$PWD")/work" ]; then
        grep -Eq '"defaultMode" *: *"plan"' "$settings"
    fi
    test "$CLAUDE_CODE_DISABLE_AGENT_VIEW" = 1
    test "$CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF" = 1
fi
test -n "$id"
test -n "$promptfile"
test -f "$promptfile"
test -f "$mcp"
test "$BOTINUUM_BOT" = demo
if [ "$PWD" = "$(dirname "$PWD")/work" ]; then
    # The protected native entry point must be unable to mutate control files.
    if (printf 'tampered' > ../SOUL.md) 2>/dev/null; then exit 90; fi
    if (printf 'tampered' > ../bot.json) 2>/dev/null; then exit 91; fi
    if (printf 'tampered' > ../state.json) 2>/dev/null; then exit 92; fi
fi
case "$allowed" in
  *mcp__botinuum_todo__add*mcp__botinuum_todo__done*) ;;
  *) exit 98 ;;
esac
test -z "$(printf '%s' "$allowed" | grep -E 'Bash|dangerously-skip-permissions' || true)"
grep -q '"botinuum_todo"' "$mcp"
grep -q '"demo"' "$mcp"
cat "$mcp" > observed-mcp.json
cat "$promptfile" > observed-prompt
printf '%s\n' "$mode" "$id" "$print" "$strict" "$promptflag" "${CLAUDE_CONFIG_DIR:-}" > observed-native
if [ "$mode" = --resume ]; then
    test -f "transcript-$id"
else
    test ! -e "transcript-$id"
fi
if [ "$print" = no ] && [ -f empty-open ]; then
    echo 'Native UI ready'
    exit 0
fi
mkdir -p "$CLAUDE_CONFIG_DIR/projects/native-test"
touch "$CLAUDE_CONFIG_DIR/projects/native-test/$id.jsonl"
if [ "$print" = yes ]; then
    cat >> "transcript-$id"
    printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
else
    echo native-interactive >> "transcript-$id"
    echo 'Native UI ready'
fi
"#;

fn cli(root: &Path) -> Command {
    let path = env::join_paths(
        std::iter::once(root.to_path_buf()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
    cmd.env("PATH", path)
        .env("HOME", root)
        .env("CLAUDE_CONFIG_DIR", root.join("inherited"));
    cmd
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

fn run(profile: &str, protect: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let bot = root.join("bot");
    fs::create_dir(root.join("inherited")).unwrap();
    fs::write(root.join("claude"), CLAUDE).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    ok(cli(root)
        .args([
            "bot",
            "init",
            "--agent",
            "claude",
            "--id",
            "demo",
            "--profile",
            profile,
        ])
        .arg(if protect {
            "--protect-control"
        } else {
            "--no-protect-control"
        })
        .arg("--dir")
        .arg(&bot)
        .output()
        .unwrap());
    let work = if protect {
        fs::write(
            bot.join("claude-settings.json"),
            r#"{"permissions":{"defaultMode":"plan"}}"#,
        )
        .unwrap();
        bot.join("work")
    } else {
        bot.clone()
    };
    fs::write(bot.join("SOUL.md"), "# Mission initiale\nPAPRIKA").unwrap();
    let open = || {
        cli(root)
            .args(["bot", "chat", "open", "--dir"])
            .arg(&bot)
            .output()
            .unwrap()
    };
    fs::write(work.join("empty-open"), "").unwrap();
    let first = open();
    if protect
        && !first.status.success()
        && String::from_utf8_lossy(&first.stderr).contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(!bot.join("state.json").exists());
        assert!(!work.join("observed-native").exists());
        eprintln!("Landlock indisponible : refus avant tout lancement natif vérifié.");
        return;
    }
    assert!(ok(first).contains("Native UI ready"));
    assert!(
        !bot.join("state.json").exists(),
        "quitter un nouveau chat vide ne doit pas réserver une session inexistante"
    );
    fs::remove_file(work.join("empty-open")).unwrap();
    assert!(ok(open()).contains("Native UI ready"));
    let state: Value = serde_json::from_slice(&fs::read(bot.join("state.json")).unwrap()).unwrap();
    let id = state["session_id"].as_str().unwrap();
    let seen = fs::read_to_string(work.join("observed-native")).unwrap();
    let expected = if profile == "dedicated" { "yes" } else { "no" };
    assert!(seen.starts_with(&format!(
        "--session-id\n{id}\nno\n{expected}\n--append-system-prompt-file\n"
    )));
    assert!(
        fs::read_to_string(work.join("observed-prompt"))
            .unwrap()
            .contains("PAPRIKA")
    );
    if profile == "dedicated" {
        assert!(seen.ends_with(&format!("{}\n", bot.join("profile/.claude").display())));
    }
    let mcp: Value =
        serde_json::from_slice(&fs::read(work.join("observed-mcp.json")).unwrap()).unwrap();
    assert_eq!(mcp["mcpServers"]["botinuum_todo"]["args"][2], "--bot");
    assert_eq!(mcp["mcpServers"]["botinuum_todo"]["args"][3], "demo");
    fs::write(bot.join("SOUL.md"), "# Nouvelle mission\nCUMIN").unwrap();
    ok(cli(root)
        .args(["bot", "run", "--prompt", "headless-message", "--dir"])
        .arg(&bot)
        .output()
        .unwrap());
    let seen = fs::read_to_string(work.join("observed-native")).unwrap();
    assert!(seen.starts_with(&format!("--resume\n{id}\nyes\n{expected}\n")));
    let context = fs::read_to_string(work.join("observed-prompt")).unwrap();
    assert!(context.contains("CUMIN"));
    assert!(!context.contains("PAPRIKA"));
    assert!(ok(open()).contains("Native UI ready"));
    let seen = fs::read_to_string(work.join("observed-native")).unwrap();
    assert!(seen.starts_with(&format!("--resume\n{id}\nno\n{expected}\n")));
    let transcript = fs::read_to_string(work.join(format!("transcript-{id}"))).unwrap();
    assert_eq!(
        transcript,
        "native-interactive\nheadless-messagenative-interactive\n"
    );
    let end: Value = serde_json::from_slice(&fs::read(bot.join("state.json")).unwrap()).unwrap();
    assert_eq!(end["session_id"], id);
}

#[test]
fn shared_native_chat_resumes_headless_session() {
    run("shared", false);
}

#[test]
fn dedicated_native_chat_resumes_headless_session() {
    run("dedicated", false);
}

#[cfg(target_os = "linux")]
#[test]
fn protected_native_chat_preserves_session_and_profile() {
    run("dedicated", true);
}
