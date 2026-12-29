#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const ID: &str = "12345678-9abc-4def-8123-456789abcdef";
const FAKE: &str = r#"#!/bin/sh
set -eu
if [ "$*" = 'mcp list --json' ]; then
  if [ -f mcp-collision ]; then echo '[{"name":"inventory","transport":{"env":{"TOKEN":"must-not-report"}}}]'; else echo '[]'; fi
  exit 0
fi
if [ "$*" = '--version' ]; then
  if [ -f unknown-cli ]; then echo 'codex-cli 0.150.1'; else echo 'codex-cli 0.149.0'; fi
  exit 0
fi
if [ "$*" = 'resume --help' ]; then
  if [ -f old-cli ]; then echo 'Usage: codex resume'; else echo 'Options: --no-daemon'; fi
  exit 0
fi
test "$BOTINUUM_BOT" = sample
id=12345678-9abc-4def-8123-456789abcdef
if [ "$1" = resume ]; then
  test -f persisted-thread
  printf '%s\n' "$@" > observed-args
  printf '%s\n' "$PWD" "$HOME" "$CODEX_HOME" "${OPENAI_API_KEY:-}" > observed-env
  if [ "$(basename "$PWD")" = work ]; then
    if (printf changed > ../SOUL.md) 2>/dev/null; then exit 31; fi
    if (printf changed > ../state.json) 2>/dev/null; then exit 32; fi
    if (touch ../runs/forged.json) 2>/dev/null; then exit 33; fi
    if (printf changed > ../AGENTS.override.md) 2>/dev/null; then exit 34; fi
    test -f ../AGENTS.override.md
    printf 'learned' >> MEMORY.md
  fi
  if [ -f fail-native ]; then exit 41; fi
  exit 0
fi
test "$*" = app-server
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) echo '{"id":1,"result":{}}' ;;
    *'"method":"initialized"'*) ;;
    *'"method":"thread/start"'*)
      printf '%s\n' "$line" >> observed-start
      printf '{"id":2,"result":{"thread":{"id":"%s","ephemeral":false}}}\n' "$id" ;;
    *'"method":"thread/name/set"'*)
      case "$line" in *'"threadId":"'"$id"'"'*) ;; *) exit 20;; esac
      touch persisted-thread
      printf '%s\n' "$line" >> observed-name
      echo '{"id":3,"result":{}}' ;;
    *'"method":"thread/resume"'*)
      test -f persisted-thread
      case "$line" in *'"threadId":"'"$id"'"'*) ;; *) exit 22;; esac
      if [ -f observed-name ] && [ ! -f observed-read ]; then
        touch observed-read
        if [ -f fail-read ]; then returned=00000000-0000-4000-8000-000000000001; else returned=$id; fi
      else
        printf '%s\n' "$line" >> observed-resume
        returned=$id
      fi
      printf '{"id":2,"result":{"thread":{"id":"%s"}}}\n' "$returned" ;;
    *'"method":"turn/start"'*)
      touch persisted-thread
      printf '%s\n' "$line" >> observed-turn
      echo '{"id":3,"result":{"turn":{"id":"turn-1"}}}'
      printf '{"method":"item/completed","params":{"threadId":"%s","item":{"type":"agentMessage","text":"ok"},"turnId":"turn-1"}}\n' "$id"
      printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"turn-1","status":"completed"}}}\n' "$id"
      exit 0 ;;
    *) exit 23 ;;
  esac
done
"#;

struct Case {
    root: TempDir,
    bot: PathBuf,
    work: PathBuf,
}

impl Case {
    fn new(profile: &str, protect: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let bot = root.path().join("bot");
        let work = if protect {
            bot.join("work")
        } else {
            bot.clone()
        };
        let fake = root.path().join("codex");
        fs::write(&fake, FAKE).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(root.path().join("inherited")).unwrap();
        let case = Self { root, bot, work };
        let mut init = case.command();
        init.args([
            "bot",
            "init",
            "--agent",
            "codex",
            "--id",
            "sample",
            "--profile",
            profile,
        ]);
        init.arg(if protect {
            "--protect-control"
        } else {
            "--no-protect-control"
        });
        success(init.arg("--dir").arg(&case.bot).output().unwrap());
        let mut config: Value =
            serde_json::from_slice(&fs::read(case.bot.join("bot.json")).unwrap()).unwrap();
        config["codexNetworkAccess"] = json!(false);
        config["systemPromptMode"] = json!("replace");
        fs::write(
            case.bot.join("bot.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        fs::write(case.bot.join("AGENTS.md"), "# CUSTOM_AGENTS_ORIGINAL\n").unwrap();
        fs::write(case.bot.join("SOUL.md"), "PAPRIKA \"citée\"\nMission.").unwrap();
        fs::write(case.work.join("MEMORY.md"), "Préférence courte").unwrap();
        case
    }

    fn command(&self) -> Command {
        let path = env::join_paths(
            std::iter::once(self.root.path().to_path_buf())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        cmd.env("PATH", path)
            .env("HOME", self.root.path())
            .env("CODEX_HOME", self.root.path().join("inherited"))
            .env("OPENAI_API_KEY", "fake-test-key");
        // Used at the end of command construction by callers; clap subcommands precede --dir.
        cmd
    }

    fn open(&self) -> Output {
        self.command()
            .args(["bot", "chat", "open", "--dir"])
            .arg(&self.bot)
            .output()
            .unwrap()
    }

    fn run(&self) -> Output {
        self.command()
            .args(["bot", "run", "--prompt", "Rappel du chat", "--dir"])
            .arg(&self.bot)
            .output()
            .unwrap()
    }

    fn args(&self) -> Vec<String> {
        fs::read_to_string(self.work.join("observed-args"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn state(&self) -> Value {
        serde_json::from_slice(&fs::read(self.bot.join("state.json")).unwrap()).unwrap()
    }

    fn contents(&self, name: &str) -> String {
        fs::read_to_string(self.work.join(name)).unwrap()
    }
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_native_args(case: &Case, mission: &str, no_daemon: bool) {
    let args = case.args();
    assert_eq!(args[0], "resume");
    assert_eq!(args.last().unwrap(), ID);
    assert!(
        args.windows(2)
            .any(|p| p == ["--sandbox", "workspace-write"])
    );
    assert!(
        args.windows(2)
            .any(|p| p == ["--ask-for-approval", "on-request"])
    );
    assert!(
        args.windows(2)
            .any(|p| p == ["-c", "approvals_reviewer=\"user\""])
    );
    assert!(
        args.windows(2)
            .any(|p| p == ["-c", "sandbox_workspace_write.network_access=false"])
    );
    assert_eq!(args.iter().any(|arg| arg == "--no-daemon"), no_daemon);
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--last" || arg == "--dangerously-bypass-approvals-and-sandbox")
    );
    assert!(
        args.windows(2)
            .any(|p| p == ["-c", "project_root_markers=[\"bot.json\"]"])
    );
    assert!(
        args.windows(2)
            .any(|p| p == ["-c", "project_doc_max_bytes=1048576"])
    );
    assert!(!args.join(" ").contains(mission));
    assert!(!args.join(" ").contains("Préférence courte"));
    assert!(
        !args
            .iter()
            .any(|arg| arg.starts_with("developer_instructions="))
    );
    let path = case.bot.join("AGENTS.override.md");
    let instructions = fs::read_to_string(&path).unwrap();
    assert!(instructions.contains(mission));
    assert!(instructions.contains("Préférence courte"));
    assert!(instructions.contains("items.sqlite"));
    assert!(instructions.contains("CUSTOM_AGENTS_ORIGINAL"));
    assert_eq!(
        fs::read_to_string(case.bot.join("AGENTS.md")).unwrap(),
        "# CUSTOM_AGENTS_ORIGINAL\n"
    );
    assert_eq!(
        fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn first_native_chat_materializes_without_turn_and_resumes_after_wake() {
    let case = Case::new("shared", false);
    success(case.open());
    let first = case.state();
    assert_eq!(first["session_id"], ID);
    let start: Value = serde_json::from_str(&case.contents("observed-start")).unwrap();
    assert_eq!(start["params"]["ephemeral"], false);
    assert_eq!(start["params"]["approvalPolicy"], "never");
    assert_eq!(start["params"]["sandbox"], "workspace-write");
    assert!(
        start["params"]["baseInstructions"]
            .as_str()
            .unwrap()
            .starts_with("# Botinuum")
    );
    assert_eq!(
        start["params"]["config"]["sandbox_workspace_write.network_access"],
        false
    );
    assert!(case.work.join("observed-name").is_file());
    assert!(case.work.join("observed-read").is_file());
    assert!(
        !case.work.join("observed-turn").exists(),
        "aucun tour de bootstrap"
    );
    assert_native_args(&case, "PAPRIKA \"citée\"", true);

    fs::write(case.bot.join("SOUL.md"), "CUMIN").unwrap();
    success(case.run());
    let resume: Value = serde_json::from_str(&case.contents("observed-resume")).unwrap();
    assert_eq!(resume["params"]["threadId"], ID);
    assert_eq!(resume["params"]["approvalPolicy"], "never");
    assert!(
        resume["params"]["developerInstructions"]
            .as_str()
            .unwrap()
            .contains("[Contexte Botinuum]")
    );
    assert!(case.contents("observed-turn").contains("CUMIN"));
    assert!(case.contents("AGENTS.override.md").contains("CUMIN"));
    assert!(!case.contents("AGENTS.override.md").contains("PAPRIKA"));
    assert_eq!(
        resume["params"]["config"]["project_root_markers"],
        json!(["bot.json"])
    );
    success(case.open());
    assert_native_args(&case, "CUMIN", true);
    assert!(!case.args().join(" ").contains("PAPRIKA"));
    assert_eq!(case.state(), first);
    assert_eq!(case.contents("observed-start").lines().count(), 1);
}

#[test]
fn existing_headless_session_opens_without_bootstrap_on_old_native_cli() {
    let case = Case::new("shared", false);
    success(case.run());
    let first = case.state();
    fs::write(case.work.join("old-cli"), "").unwrap();
    success(case.open());
    assert_native_args(&case, "PAPRIKA", false);
    assert_eq!(case.state(), first);
    assert!(!case.work.join("observed-name").exists());
    assert_eq!(case.contents("observed-start").lines().count(), 1);
}

#[test]
fn failed_cold_identity_check_does_not_publish_state_or_launch_native_ui() {
    let case = Case::new("shared", false);
    fs::write(case.work.join("fail-read"), "").unwrap();
    let output = case.open();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("session préparée"));
    assert!(!case.bot.join("state.json").exists());
    assert!(!case.work.join("observed-args").exists());
}

#[test]
fn failed_native_ui_keeps_identity_and_retry_does_not_create_new_session() {
    let case = Case::new("shared", false);
    fs::write(case.work.join("fail-native"), "").unwrap();
    assert!(!case.open().status.success());
    let first = case.state();
    fs::remove_file(case.work.join("fail-native")).unwrap();
    success(case.open());
    assert_eq!(case.state(), first);
    assert_eq!(case.contents("observed-start").lines().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn native_codex_dedicated_profile_respects_landlock_or_refuses_early() {
    let case = Case::new("dedicated", true);
    let soul = fs::read(case.bot.join("SOUL.md")).unwrap();
    let output = case.open();
    if !output.status.success()
        && String::from_utf8_lossy(&output.stderr).contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(!case.bot.join("state.json").exists());
        assert!(!case.work.join("observed-args").exists());
        eprintln!("Landlock indisponible : refus précoce vérifié.");
        return;
    }
    success(output);
    assert_native_args(&case, "PAPRIKA", true);
    let observed = case.contents("observed-env");
    let values = observed.split('\n').collect::<Vec<_>>();
    assert_eq!(Path::new(values[0]), case.work);
    assert_eq!(Path::new(values[1]), case.bot.join("profile"));
    assert_eq!(Path::new(values[2]), case.bot.join("profile/.codex"));
    assert_eq!(values[3], "");
    assert_eq!(fs::read(case.bot.join("SOUL.md")).unwrap(), soul);
    assert_eq!(case.state()["session_id"], ID);
    assert!(!case.bot.join("runs/forged.json").exists());
    assert!(case.contents("MEMORY.md").ends_with("learned"));
}

#[test]
fn native_chat_never_overwrites_a_user_override_or_symlink() {
    let case = Case::new("shared", false);
    let path = case.bot.join("AGENTS.override.md");
    fs::write(&path, "Mon override personnel").unwrap();
    let refused = case.open();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("n’est pas géré par Botinuum"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "Mon override personnel");
    assert!(!case.bot.join("state.json").exists());
    // Existing headless-only bots remain compatible with their project override.
    success(case.run());
    assert_eq!(fs::read_to_string(&path).unwrap(), "Mon override personnel");
    fs::remove_file(&path).unwrap();
    let target = case.root.path().join("outside");
    fs::write(&target, "Mon fichier externe").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(!case.open().status.success());
    assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(target).unwrap(), "Mon fichier externe");
}

#[cfg(target_os = "linux")]
#[test]
fn protected_native_cli_without_explicit_daemon_control_requires_verified_version() {
    let case = Case::new("dedicated", true);
    fs::write(case.work.join("old-cli"), "").unwrap();
    fs::write(case.work.join("unknown-cli"), "").unwrap();
    let output = case.open();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(!case.bot.join("state.json").exists());
        return;
    }
    assert!(
        stderr.contains("Réutilisation du daemon non vérifiée"),
        "{stderr}"
    );
    assert!(!case.bot.join("state.json").exists());
    assert!(!case.bot.join("AGENTS.override.md").exists());
    fs::remove_file(case.work.join("unknown-cli")).unwrap();
    success(case.open());
    assert_native_args(&case, "PAPRIKA", false);
}

#[test]
fn shared_codex_mcp_names_cannot_inherit_conflicting_policy() {
    let c = Case::new("shared", false);
    let path = c.bot.join("bot.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["mcpServers"] = json!({"inventory":{"command":"cat","allowedTools":["list"]}});
    fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
    fs::write(c.work.join("mcp-collision"), "").unwrap();
    for output in [c.run(), c.open()] {
        assert!(!output.status.success());
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(err.contains("nom réservé ou sélectionné"), "{err}");
        assert!(!err.contains("must-not-report"));
    }
    assert!(!c.bot.join("state.json").exists());
    fs::remove_file(c.work.join("mcp-collision")).unwrap();
    success(c.open());
    let args = c.args().join("\n");
    assert!(args.contains("mcp_servers.inventory.default_tools_approval_mode=\"prompt\""));
    assert!(args.contains("mcp_servers.botinuum_todo.default_tools_approval_mode=\"approve\""));
    assert!(args.contains("mcp_servers.inventory.tools.list.approval_mode=\"approve\""));
    assert!(!args.contains("mcp_servers.inventory.tools.add"));
    assert!(args.contains("mcp-proxy"));
    assert!(!args.contains("cat"));
    let start: Value = serde_json::from_str(c.contents("observed-start").trim()).unwrap();
    assert_eq!(
        start["params"]["config"]["mcp_servers.inventory.default_tools_approval_mode"],
        "prompt"
    );
}

#[test]
fn task_worktree_cwd_and_git_metadata_root_are_used_for_both_codex_modes() {
    let case = Case::new("dedicated", false);
    let source = case.root.path().join("source");
    fs::create_dir(&source).unwrap();
    let git = |args: &[&str]| {
        success(
            Command::new("git")
                .arg("-C")
                .arg(&source)
                .args(args)
                .output()
                .unwrap(),
        )
    };
    git(&["init", "--quiet"]);
    fs::write(source.join("code.txt"), "code").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=Smoke",
        "-c",
        "user.email=smoke@example.invalid",
        "commit",
        "--quiet",
        "-m",
        "fixture",
    ]);
    let config_file = case.bot.join("bot.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&config_file).unwrap()).unwrap();
    config["worktreeRepositories"] = json!({"code":source});
    fs::write(&config_file, serde_json::to_vec(&config).unwrap()).unwrap();
    success(
        case.command()
            .arg("--db")
            .arg(case.work.join("items.sqlite"))
            .args([
                "--bot", "sample", "add", "--key", "code", "--title", "Fixture",
            ])
            .output()
            .unwrap(),
    );
    let prepared = case
        .command()
        .args([
            "bot", "worktree", "prepare", "--item", "1", "--repo", "code", "--json", "--dir",
        ])
        .arg(&case.bot)
        .output()
        .unwrap();
    assert!(prepared.status.success(), "{prepared:?}");
    let row: Value = serde_json::from_slice(&prepared.stdout).unwrap();
    let worktree = PathBuf::from(row["worktree"].as_str().unwrap());
    let common = PathBuf::from(row["git_dir"].as_str().unwrap());
    success(
        case.command()
            .args(["bot", "worktree", "open", "--item", "1", "--dir"])
            .arg(&case.bot)
            .output()
            .unwrap(),
    );
    let state: Value =
        serde_json::from_slice(&fs::read(case.bot.join("chats/task-wt-1/state.json")).unwrap())
            .unwrap();
    assert_eq!(state["session_id"], ID);
    let start: Value = serde_json::from_str(
        fs::read_to_string(worktree.join("observed-start"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(start["params"]["cwd"], json!(worktree));
    assert_eq!(
        start["params"]["config"]["sandbox_workspace_write.writable_roots"],
        json!([common])
    );
    let args = fs::read_to_string(worktree.join("observed-args")).unwrap();
    assert!(args.contains(&format!(
        "sandbox_workspace_write.writable_roots={}",
        json!([common])
    )));
    let doc = fs::read_to_string(case.bot.join("AGENTS.override.md")).unwrap();
    assert!(doc.contains("CUSTOM_AGENTS_ORIGINAL") && doc.contains("item #1"));
    success(
        case.command()
            .args([
                "bot",
                "run",
                "--thread",
                "task-wt-1",
                "--prompt",
                "continuation",
                "--dir",
            ])
            .arg(&case.bot)
            .output()
            .unwrap(),
    );
    let resume: Value = serde_json::from_str(
        fs::read_to_string(worktree.join("observed-resume"))
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(resume["params"]["cwd"], json!(worktree));
    assert_eq!(
        resume["params"]["config"]["sandbox_workspace_write.writable_roots"],
        json!([common])
    );
    assert_eq!(resume["params"]["threadId"], ID);
    assert!(!case.bot.join("state.json").exists());
}
