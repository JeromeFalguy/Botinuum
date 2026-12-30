#![cfg(unix)]
use serde_json::Value;
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const ENGINE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
id=
print=no
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print) print=yes; shift ;;
    --resume|--session-id) id=$2; shift 2 ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    --strict-mcp-config) shift ;;
    *) exit 99 ;;
  esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
if [ "$print" = no ]; then
  printf '%s\n' learned-native >> MEMORY.md
  exit
fi
message=$(cat)
printf '%s\n' "$message" >> MEMORY.md
if [ "$message" = "interrupted" ]; then
  touch engine-ready
  while [ -e hold-engine ]; do sleep 0.05; done
fi
[ "$message" != "failed" ] || exit 5
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

struct Case {
    tmp: TempDir,
    bot: PathBuf,
}
impl Case {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let bot = tmp.path().join("bot");
        fs::write(tmp.path().join("claude"), ENGINE).unwrap();
        fs::set_permissions(tmp.path().join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let f = Self { tmp, bot };
        ok(f.command(&["init", "--id", "sample"]).output().unwrap());
        f
    }
    fn command(&self, args: &[&str]) -> Command {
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
    fn memory(&self, args: &[&str]) -> Output {
        let mut all = vec!["memory"];
        all.extend(args);
        self.command(&all).output().unwrap()
    }
    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&ok(self.memory(args))).unwrap()
    }
    fn list(&self) -> Vec<Value> {
        self.json(&["list"]).as_array().unwrap().clone()
    }
    fn current(&self) -> String {
        fs::read_to_string(self.bot.join("MEMORY.md")).unwrap()
    }
}
fn ok(out: Output) -> String {
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn observed_versions_follow_manual_native_headless_and_failed_turns() {
    let c = Case::new();
    let initial = c.list();
    assert_eq!(initial.len(), 1);
    let initial_id = initial[0]["id"].as_str().unwrap();
    let initial_memory = c.current();
    ok(c.command(&["run", "--prompt", "learned-run"])
        .output()
        .unwrap());
    ok(c.command(&["chat", "new", "--name", "review"])
        .output()
        .unwrap());
    ok(c.command(&["chat", "open", "--thread", "review"])
        .output()
        .unwrap());
    assert!(
        !c.command(&["run", "--prompt", "failed"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let latest = c.list();
    assert_eq!(latest.len(), 4);
    assert_eq!(latest[0]["reason"], "after-run");
    assert_eq!(latest[1]["reason"], "after-chat");
    assert_eq!(latest[2]["reason"], "after-run");
    assert_eq!(latest[3]["reason"], "init");
    assert!(latest[0]["run_id"].is_string());
    let current = c.current();
    assert!(current.ends_with("learned-run\nlearned-native\nfailed\n"));
    let show = c.json(&["show", "--id", initial_id]);
    assert_eq!(show["content"], initial_memory);
    let delta = c.json(&["diff", "--from", initial_id]);
    assert_eq!(
        delta["added"],
        serde_json::json!(["learned-run\n", "learned-native\n", "failed\n"])
    );

    let old = c.json(&["restore", "--id", initial_id]);
    fs::write(c.bot.join("MEMORY.md"), "edited after preview").unwrap();
    assert!(
        !c.memory(&[
            "restore",
            "--id",
            initial_id,
            "--apply",
            "--expect",
            old["expect"].as_str().unwrap()
        ])
        .status
        .success()
    );
    assert_eq!(c.current(), "edited after preview");
    let new = c.json(&["restore", "--id", initial_id]);
    ok(c.memory(&[
        "restore",
        "--id",
        initial_id,
        "--apply",
        "--expect",
        new["expect"].as_str().unwrap(),
    ]));
    assert_eq!(c.current(), initial_memory);
    let versions = c.list();
    assert_eq!(versions.len(), 6);
    assert_eq!(versions[0]["reason"], "restore");
    assert_eq!(
        versions[0]["revision"],
        versions.last().unwrap()["revision"]
    );
    assert_ne!(versions[0]["id"], versions.last().unwrap()["id"]);
    let prune = c.json(&["prune", "--keep", "2"]);
    assert_eq!(prune["remove"].as_array().unwrap().len(), 4);
    assert_eq!(c.list().len(), 6);
    ok(c.memory(&[
        "prune",
        "--keep",
        "2",
        "--apply",
        "--expect",
        prune["expect"].as_str().unwrap(),
    ]));
    assert_eq!(c.list().len(), 2);
    assert_eq!(c.current(), initial_memory);
}

#[test]
fn interrupted_engine_memory_recovered_next_observation() {
    let c = Case::new();
    fs::write(c.bot.join("hold-engine"), "").unwrap();
    let mut child = c
        .command(&["run", "--prompt", "interrupted"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !c.bot.join("engine-ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(8));
        thread::sleep(Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
        !c.memory(&["list"]).status.success(),
        "engine retains the bot lock"
    );
    fs::remove_file(c.bot.join("hold-engine")).unwrap();
    let start = Instant::now();
    loop {
        let result = c.memory(&["list"]);
        if result.status.success() {
            let list: Value = serde_json::from_str(&ok(result)).unwrap();
            assert_eq!(list.as_array().unwrap().len(), 2);
            assert_eq!(list[0]["reason"], "observed");
            let recovered = c.json(&["show", "--id", list[0]["id"].as_str().unwrap()]);
            assert!(
                recovered["content"]
                    .as_str()
                    .unwrap()
                    .ends_with("interrupted\n")
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{result:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn absent_empty_and_links_are_handled_without_overwriting_other_files() {
    let c = Case::new();
    fs::remove_file(c.bot.join("MEMORY.md")).unwrap();
    let absent = c.list()[0].clone();
    assert_eq!(absent["present"], false);
    fs::write(c.bot.join("MEMORY.md"), "").unwrap();
    let empty = c.list()[0].clone();
    assert_eq!(empty["present"], true);
    assert_ne!(empty["revision"], absent["revision"]);
    let id = absent["id"].as_str().unwrap();
    let preview = c.json(&["restore", "--id", id]);
    ok(c.memory(&[
        "restore",
        "--id",
        id,
        "--apply",
        "--expect",
        preview["expect"].as_str().unwrap(),
    ]));
    assert!(!c.bot.join("MEMORY.md").exists());
    let outside = c.tmp.path().join("outside");
    fs::write(&outside, "unchanged").unwrap();
    symlink(&outside, c.bot.join("MEMORY.md")).unwrap();
    assert!(!c.memory(&["list"]).status.success());
    assert!(
        !c.command(&["run", "--prompt", "learned"])
            .output()
            .unwrap()
            .status
            .success()
    );
    fs::remove_file(c.bot.join("MEMORY.md")).unwrap();
    fs::hard_link(&outside, c.bot.join("MEMORY.md")).unwrap();
    assert!(!c.memory(&["list"]).status.success());
    assert_eq!(
        c.json(&["list", "--saved-only"]).as_array().unwrap().len(),
        4
    );
    assert_eq!(fs::read_to_string(outside).unwrap(), "unchanged");
}
