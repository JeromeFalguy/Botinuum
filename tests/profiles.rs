#![cfg(target_os = "linux")]

use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

const SCRIPT: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo '2.1.258'; exit; }
if [ "$*" = "auth login" ]; then printf "%s" "$CLAUDE_CONFIG_DIR" > "$HOME/login-observed"; exit; fi
mode=$8
id=$9
cat >/dev/null
test -f AGENTS.md
if [ "${10:-}" = "--strict-mcp-config" ]; then
    shift 1
fi
if [ "$PWD" = "$(dirname "$PWD")/work" ]; then
    test "${10:-} ${11:-}" = "--setting-sources user"
    test "${12:-}" = "--settings"
    test "${13:-}" = "$(dirname "$PWD")/claude-settings.json"
    test -f "${13}"
    touch "$CLAUDE_CONFIG_DIR/projects/session-observed"
    if (echo changed > ../SOUL.md) 2>/dev/null; then exit 15; fi
    if (echo changed > ../bot.json) 2>/dev/null; then exit 16; fi
    if (echo changed > ../state.json) 2>/dev/null; then exit 17; fi
    if (touch ../runs/forged.json) 2>/dev/null; then exit 18; fi
    if (mv ../runs ../renamed-runs) 2>/dev/null; then exit 19; fi
    if (touch ../memory-history/forged.json) 2>/dev/null; then exit 20; fi
    shift 4
fi
test "${10:-}" = "--mcp-config"
test -f "${11}"
echo learned >> MEMORY.md
printf '%s\n' "$HOME" "${CLAUDE_CONFIG_DIR:-}" "${ANTHROPIC_API_KEY:-}" "$mode" > observed
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

fn ok(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
fn cli(root: &Path) -> Command {
    let path = env::join_paths(
        std::iter::once(root.to_path_buf()).chain(env::split_paths(&env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
    c.env("PATH", path)
        .env("HOME", root)
        .env("CLAUDE_CONFIG_DIR", root.join("inherited"))
        .env("ANTHROPIC_API_KEY", "fake-test-key");
    c
}

#[test]
fn dedicated_profile_uses_separate_auth() {
    exercise("dedicated", false);
}

#[test]
fn shared_profile_preserves_environment() {
    exercise("shared", false);
}

#[test]
fn shared_and_dedicated_profiles_protect_control_or_fail_closed() {
    exercise("shared", true);
    exercise("dedicated", true);
}

fn exercise(profile: &str, protect: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bot = root.join("bot");
    fs::create_dir(root.join("inherited")).unwrap();
    fs::write(root.join("claude"), SCRIPT).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut init = cli(root);
    init.args([
        "bot",
        "init",
        "--id",
        "sample",
        "--agent",
        "claude",
        "--profile",
        profile,
    ]);
    if protect {
        init.arg("--protect-control");
    } else {
        init.arg("--no-protect-control");
    }
    ok(init.arg("--dir").arg(&bot).output().unwrap());
    if protect {
        fs::write(bot.join("claude-settings.json"), "{}").unwrap();
    }
    let run = || {
        cli(root)
            .args(["bot", "run", "--prompt", "test", "--dir"])
            .arg(&bot)
            .output()
            .unwrap()
    };
    let first = run();
    if protect
        && !first.status.success()
        && String::from_utf8_lossy(&first.stderr).contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(!bot.join("state.json").exists());
        assert!(!bot.join("work/observed").exists());
        eprintln!("Ce noyau ne fournit pas Landlock ; refus avant le lancement vérifié.");
        return;
    }
    if protect {
        let stderr = String::from_utf8_lossy(&first.stderr);
        assert!(stderr.contains("Protection des écritures : Landlock ABI "));
        eprint!("{stderr}");
    }
    ok(first);
    ok(run());
    let history = cli(root)
        .args(["bot", "memory", "list", "--dir"])
        .arg(&bot)
        .output()
        .unwrap();
    assert!(history.status.success(), "{history:?}");
    let versions: Value = serde_json::from_slice(&history.stdout).unwrap();
    assert_eq!(versions.as_array().unwrap().len(), 3);
    assert_eq!(versions[0]["reason"], "after-run");
    let work = if protect {
        bot.join("work")
    } else {
        bot.clone()
    };
    if profile == "dedicated" {
        ok(cli(root)
            .args(["bot", "login", "--dir"])
            .arg(&bot)
            .output()
            .unwrap());
        assert_eq!(
            fs::read_to_string(bot.join("profile/login-observed")).unwrap(),
            bot.join("profile/.claude").to_string_lossy()
        );
    }
    let observed = fs::read_to_string(work.join("observed")).unwrap();
    let values: Vec<_> = observed.lines().collect();
    if profile == "dedicated" {
        assert_eq!(Path::new(values[0]), bot.join("profile"));
        assert_eq!(Path::new(values[1]), bot.join("profile/.claude"));
        assert_eq!(values[2], "");
    } else {
        assert_eq!(Path::new(values[0]), root);
        assert_eq!(Path::new(values[1]), root.join("inherited"));
        assert_eq!(values[2], "fake-test-key");
    }
    assert_eq!(values[3], "--resume");
    if protect {
        assert!(
            Path::new(values[1])
                .join("projects/session-observed")
                .is_file()
        );
    }
    assert_eq!(fs::read_dir(bot.join("runs")).unwrap().count(), 2);

    let config_file = bot.join("bot.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&config_file).unwrap()).unwrap();
    cfg["profile"] = if profile == "shared" {
        "dedicated"
    } else {
        "shared"
    }
    .into();
    fs::write(&config_file, serde_json::to_vec(&cfg).unwrap()).unwrap();
    let output = run();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("profil ne correspond plus"));
}

#[test]
fn dedicated_codex_app_server_uses_the_dedicated_home() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let bot = root.join("bot");
    fs::write(root.join("codex"), r#"#!/bin/sh
set -eu
test "$CODEX_HOME" = "$HOME/.codex"
test -z "${OPENAI_API_KEY:-}"
if [ "$*" = login ]; then touch "$CODEX_HOME/login-observed"; exit; fi
if [ "$*" = 'mcp list --json' ]; then echo '[]'; exit 0; fi
test "$*" = app-server
test -f "$CODEX_HOME/login-observed"
printf '%s' "$CODEX_HOME" > observed
id=12345678-9abc-4def-8123-456789abcdef
while IFS= read -r line; do
    case "$line" in
      *'"method":"initialize"'*) echo '{"id":1,"result":{}}' ;;
      *'"method":"initialized"'*) ;;
      *'"method":"thread/start"'*|*'"method":"thread/resume"'*) printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$id" ;;
      *'"method":"turn/start"'*)
        echo '{"id":3,"result":{"turn":{"id":"t"}}}'
        printf '{"method":"item/completed","params":{"threadId":"%s","item":{"type":"agentMessage","text":"ok"},"turnId":"t"}}\n' "$id"
        printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"t","status":"completed"}}}\n' "$id"
        exit 0
        ;;
      *) exit 20 ;;
    esac
done
"#).unwrap();
    fs::set_permissions(root.join("codex"), fs::Permissions::from_mode(0o700)).unwrap();
    let command = || {
        let mut c = cli(root);
        c.env("CODEX_HOME", root.join("inherited"))
            .env("OPENAI_API_KEY", "fake-test-key");
        c
    };
    ok(command()
        .args([
            "bot",
            "init",
            "--agent",
            "codex",
            "--profile",
            "dedicated",
            "--no-protect-control",
            "--id",
            "sample",
            "--dir",
        ])
        .arg(&bot)
        .output()
        .unwrap());
    ok(command()
        .args(["bot", "login", "--dir"])
        .arg(&bot)
        .output()
        .unwrap());
    for _ in 0..2 {
        ok(command()
            .args(["bot", "run", "--prompt", "test", "--dir"])
            .arg(&bot)
            .output()
            .unwrap());
    }
    assert_eq!(
        fs::read_to_string(bot.join("observed")).unwrap(),
        bot.join("profile/.codex").to_string_lossy()
    );
}
