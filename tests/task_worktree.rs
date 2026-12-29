#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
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
printf '%s\n' "$PWD" > observed-cwd
if [ -f tracked.txt ]; then
  printf '%s\n' "$id" > task-change.txt
  git add task-change.txt
  git -c user.name=Smoke -c user.email=smoke@example.invalid commit --quiet --allow-empty -m 'isolated task change'
  # Dedicated protected HOME = bot/profile. Original repo is sibling of bot.
  if [ -e "$HOME/../work" ]; then
    if (printf tamper > "$HOME/../../source/owner-file") 2>/dev/null; then exit 88; fi
  fi
fi
if [ "$print" = no ]; then
 printf '%s\n' interactive >> "transcript-$id"
 exit
fi
message=$(cat)
printf '%s\n' "$message" >> "transcript-$id"
printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
"#;

fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn error(out: Output, needle: &str) {
    assert!(!out.status.success(), "unexpected success: {out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(needle),
        "{out:?}"
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    ok(Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap())
}

struct Fixture {
    tmp: TempDir,
    bot: PathBuf,
    source: PathBuf,
    db: PathBuf,
    work: PathBuf,
}
impl Fixture {
    fn new(protected: bool) -> Self {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let source = root.join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet"]);
        fs::write(source.join("tracked.txt"), "original").unwrap();
        fs::write(source.join("owner-file"), "unchanged").unwrap();
        git(&source, &["add", "."]);
        git(
            &source,
            &[
                "-c",
                "user.name=Smoke",
                "-c",
                "user.email=smoke@example.invalid",
                "commit",
                "--quiet",
                "-m",
                "original",
            ],
        );
        let bot = root.join("bot");
        let work = if protected {
            bot.join("work")
        } else {
            bot.clone()
        };
        let db = work.join("items.sqlite");
        fs::write(root.join("claude"), ENGINE).unwrap();
        fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let f = Self {
            tmp,
            bot,
            source,
            db,
            work,
        };
        ok(f.bot(&[
            "init",
            "--id",
            "sample",
            "--profile",
            "dedicated",
            if protected {
                "--protect-control"
            } else {
                "--no-protect-control"
            },
        ])
        .output()
        .unwrap());
        f.config(json!({"code":f.source}));
        f
    }
    fn base(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        let path = env::join_paths(
            std::iter::once(self.tmp.path().to_owned())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        c.env("PATH", path)
            .env("HOME", self.tmp.path())
            .arg("--db")
            .arg(&self.db);
        c
    }
    fn bot(&self, args: &[&str]) -> Command {
        let mut c = self.base();
        c.arg("bot").args(args).arg("--dir").arg(&self.bot);
        c
    }
    fn config(&self, repos: Value) {
        let path = self.bot.join("bot.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        config["worktreeRepositories"] = repos;
        fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    }
    fn item(&self, key: &str) -> String {
        let result = ok(self
            .base()
            .args([
                "--bot",
                "sample",
                "add",
                "--key",
                key,
                "--title",
                "Code task",
                "--json",
            ])
            .output()
            .unwrap());
        serde_json::from_str::<Value>(&result).unwrap()["id"].to_string()
    }
    fn prepare(&self, item: &str) -> Output {
        self.bot(&[
            "worktree", "prepare", "--item", item, "--repo", "code", "--json",
        ])
        .output()
        .unwrap()
    }
    fn state(&self, thread: &str) -> Value {
        let dir = if thread == "main" {
            self.bot.clone()
        } else {
            self.bot.join("chats").join(thread)
        };
        serde_json::from_slice(&fs::read(dir.join("state.json")).unwrap()).unwrap()
    }
}
fn checked(out: Output) -> Value {
    serde_json::from_str(&ok(out)).unwrap()
}

fn exercise(protected: bool) {
    let f = Fixture::new(protected);
    let first = f.item("first");
    let second = f.item("second");
    let original = git(&f.source, &["rev-parse", "HEAD"]);
    let prep = f.prepare(&first);
    if protected
        && !prep.status.success()
        && String::from_utf8_lossy(&prep.stderr).contains("Protection Landlock indisponible")
        && env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none()
    {
        assert!(!f.work.join("project-worktrees").exists());
        return;
    }
    let one = checked(prep);
    assert_eq!(one["ready"], true);
    assert_eq!(checked(f.prepare(&first)), one);
    let two = checked(f.prepare(&second));
    assert_ne!(one["worktree"], two["worktree"]);
    let path = PathBuf::from(one["worktree"].as_str().unwrap());
    let other = PathBuf::from(two["worktree"].as_str().unwrap());
    assert_eq!(
        git(&path, &["branch", "--show-current"]).trim(),
        format!("botinuum/item-{first}")
    );
    assert_eq!(git(&path, &["remote"]), "");
    assert_eq!(git(&path, &["rev-parse", "HEAD"]), original);
    let thread = one["thread"].as_str().unwrap();
    error(
        f.bot(&["chat", "new", "--name", thread]).output().unwrap(),
        "existe",
    );
    ok(f.bot(&["worktree", "open", "--item", &first])
        .output()
        .unwrap());
    let session = f.state(thread);
    assert_eq!(
        fs::read_to_string(path.join("observed-cwd"))
            .unwrap()
            .trim(),
        path.to_str().unwrap()
    );
    assert_eq!(
        git(&path, &["status", "--short"])
            .lines()
            .filter(|l| l.contains("task-change.txt"))
            .count(),
        0
    );
    assert!(path.join("task-change.txt").exists());
    assert_ne!(git(&path, &["rev-parse", "HEAD"]), original);
    assert!(!other.join("task-change.txt").exists());
    assert_eq!(git(&f.source, &["rev-parse", "HEAD"]), original);
    assert_eq!(git(&f.source, &["status", "--short"]), "");
    assert_eq!(
        fs::read_to_string(f.source.join("owner-file")).unwrap(),
        "unchanged"
    );
    ok(f.bot(&["run", "--thread", thread, "--prompt", "continue"])
        .output()
        .unwrap());
    ok(f.bot(&["chat", "archive", "--thread", thread])
        .output()
        .unwrap());
    ok(f.bot(&["worktree", "open", "--item", &first])
        .output()
        .unwrap());
    assert_eq!(f.state(thread), session);
    let transcript = path.join(format!(
        "transcript-{}",
        session["session_id"].as_str().unwrap()
    ));
    assert_eq!(
        fs::read_to_string(transcript).unwrap(),
        "interactive\ncontinue\ninteractive\n"
    );
    ok(f.bot(&["chat", "open"]).output().unwrap());
    assert_ne!(f.state("main")["session_id"], session["session_id"]);
    assert_eq!(
        fs::read_to_string(f.work.join("observed-cwd"))
            .unwrap()
            .trim(),
        f.work.to_str().unwrap()
    );
    assert_eq!(
        checked(
            f.bot(&["worktree", "show", "--item", &first, "--json"])
                .output()
                .unwrap()
        ),
        one
    );
    assert_eq!(
        checked(f.bot(&["worktree", "list", "--json"]).output().unwrap())
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn actual_git_worktrees_preserve_task_native_session_and_original_repo() {
    exercise(false);
}
#[cfg(target_os = "linux")]
#[test]
fn protected_git_worktree_does_not_expand_original_repository_access() {
    exercise(true);
}

#[test]
fn invalid_aliases_and_tampered_paths_refuse_without_engine_launch() {
    let f = Fixture::new(false);
    let item = f.item("code");
    error(
        f.bot(&[
            "worktree",
            "prepare",
            "--item",
            &item,
            "--repo",
            "../source",
        ])
        .output()
        .unwrap(),
        "non autorisé",
    );
    let link = f.tmp.path().join("link");
    symlink(&f.source, &link).unwrap();
    f.config(json!({"code":link}));
    error(f.prepare(&item), "ordinaire");
    f.config(json!({"code":f.source}));
    error(f.prepare("9999"), "Item inconnu");
    let info = checked(f.prepare(&item));
    let path = PathBuf::from(info["worktree"].as_str().unwrap());
    let moved = path.with_file_name("original-worktree");
    fs::rename(&path, &moved).unwrap();
    symlink(&f.source, &path).unwrap();
    error(
        f.bot(&["worktree", "open", "--item", &item])
            .output()
            .unwrap(),
        "ordinaire",
    );
    assert!(!f.source.join("observed-cwd").exists());
    fs::remove_file(&path).unwrap();
    fs::rename(&moved, &path).unwrap();
    fs::write(
        path.join(".git"),
        format!("gitdir: {}\n", f.source.join(".git").display()),
    )
    .unwrap();
    error(
        f.bot(&["worktree", "open", "--item", &item])
            .output()
            .unwrap(),
        "clone Botinuum attendu",
    );
    assert!(!path.join("observed-cwd").exists());
}

#[test]
fn scoped_mcp_prepares_only_registered_repository_for_own_item() {
    let f = Fixture::new(false);
    let id = f.item("code").parse::<i64>().unwrap();
    let mut child = f
        .base()
        .args(["--bot", "sample", "todo-mcp", "--dir"])
        .arg(&f.bot)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id, method, params: Value| {
        writeln!(
            &mut input,
            "{}",
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
        )
        .unwrap();
        let mut result = String::new();
        output.read_line(&mut result).unwrap();
        serde_json::from_str::<Value>(&result).unwrap()["result"].clone()
    };
    let tools = rpc(1, "tools/list", json!({}));
    assert!(
        tools["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "prepare_worktree")
    );
    let bad = rpc(
        2,
        "tools/call",
        json!({"name":"prepare_worktree","arguments":{"item":id,"repo":f.source}}),
    );
    assert_eq!(bad["isError"], true);
    let bad = rpc(
        3,
        "tools/call",
        json!({"name":"prepare_worktree","arguments":{"item":id,"repo":"code","source":f.source}}),
    );
    assert_eq!(bad["isError"], true);
    let result = rpc(
        4,
        "tools/call",
        json!({"name":"prepare_worktree","arguments":{"item":id,"repo":"code"}}),
    );
    assert_eq!(result["isError"], false, "{result}");
    let info: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(info["ready"], true);
    assert!(
        !f.bot.join("chats").exists(),
        "The tool does not forge owner thread metadata."
    );
    assert_eq!(
        checked(
            f.bot(&["worktree", "show", "--item", &id.to_string(), "--json"])
                .output()
                .unwrap()
        ),
        info
    );
    drop(input);
    assert!(child.wait().unwrap().success());
}

#[test]
fn delegation_staged_in_work_resumes_once_and_uses_same_task_thread() {
    let f = Fixture::new(false);
    let id = f.item("delegate");
    let id_numeric = id.parse::<i64>().unwrap();
    let mut child = f
        .base()
        .args(["--bot", "sample", "todo-mcp", "--dir"])
        .arg(&f.bot)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = |id, prompt: &str| {
        writeln!(&mut input,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"prepare_worktree","arguments":{"item":id_numeric,"repo":"code","prompt":prompt}}})).unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    };
    let one = rpc(1, "Implement fixture");
    assert_eq!(one["isError"], false, "{one}");
    let duplicate = rpc(2, "Implement fixture");
    assert_eq!(duplicate, one);
    assert_eq!(rpc(3, "Different task")["isError"], true);
    let info: Value = serde_json::from_str(one["content"][0]["text"].as_str().unwrap()).unwrap();
    let path = PathBuf::from(info["worktree"].as_str().unwrap());
    let thread = info["thread"].as_str().unwrap();
    let delegation = info["delegation_id"].as_str().unwrap();
    assert!(!f.bot.join("chats").exists());
    drop(input);
    assert!(child.wait().unwrap().success());
    // Simulate process exit after the MCP persisted the request but before
    // its original parent could promote it. The next drainer owns the lease.
    ok(f.bot(&["chat", "drain"]).output().unwrap());
    let records = checked(f.bot(&["chat", "queue", "--json"]).output().unwrap());
    assert_eq!(records.as_array().unwrap().len(), 1);
    assert_eq!(records[0]["id"], delegation);
    assert_eq!(records[0]["thread"], thread);
    assert_eq!(records[0]["status"], "succeeded");
    let session = f.state(thread);
    let transcript = path.join(format!(
        "transcript-{}",
        session["session_id"].as_str().unwrap()
    ));
    assert!(
        fs::read_to_string(&transcript)
            .unwrap()
            .contains("Implement fixture")
    );
    // Repeated recovery must never submit the same initial agent turn again.
    ok(f.bot(&["chat", "drain"]).output().unwrap());
    assert_eq!(
        checked(f.bot(&["chat", "queue", "--json"]).output().unwrap()),
        records
    );
    ok(f.bot(&["worktree", "open", "--item", &id])
        .output()
        .unwrap());
    assert_eq!(f.state(thread), session);
    assert!(
        fs::read_to_string(&transcript)
            .unwrap()
            .ends_with("interactive\n")
    );
}

#[test]
fn delegation_respects_bot_pause_until_explicit_resume() {
    let f = Fixture::new(false);
    let item = f.item("paused");
    ok(f.bot(&["automation", "pause"]).output().unwrap());
    let row = checked(
        f.bot(&[
            "worktree", "prepare", "--repo", "code", "--item", &item, "--prompt", "go later",
            "--json",
        ])
        .output()
        .unwrap(),
    );
    assert!(row["delegation_id"].is_string());
    assert!(!f.bot.join("chats").exists());
    ok(f.bot(&["automation", "resume"]).output().unwrap());
    ok(f.bot(&["chat", "drain"]).output().unwrap());
    assert_eq!(
        checked(f.bot(&["chat", "queue", "--json"]).output().unwrap())[0]["status"],
        "succeeded"
    );
}

#[test]
fn management_refuses_mutable_git_filters_without_invoking_them() {
    let f = Fixture::new(false);
    let first = f.item("first");
    let second = f.item("second");
    let info = checked(f.prepare(&first));
    let bare = PathBuf::from(info["git_dir"].as_str().unwrap());
    // Simulate a bot-written local config, including a potentially executable
    // filter. Owner prepare must not use it to create a new checkout.
    let marker = f.tmp.path().join("filter-executed");
    git(
        &bare,
        &[
            "config",
            "filter.bad.smudge",
            &format!("touch '{}'", marker.display()),
        ],
    );
    error(f.prepare(&second), "Configuration Git locale non reconnue");
    assert!(!marker.exists());
    assert!(
        !bare
            .parent()
            .unwrap()
            .join("tasks")
            .join(format!("item-{second}"))
            .exists()
    );
}

#[test]
fn worktree_item_id_never_rebinds_to_another_todo_database() {
    let f = Fixture::new(false);
    let item = f.item("original");
    checked(f.prepare(&item));
    let other = f.tmp.path().join("other.sqlite");
    let bin = env!("CARGO_BIN_EXE_botinuum");
    ok(Command::new(bin)
        .arg("--db")
        .arg(&other)
        .args([
            "--bot",
            "sample",
            "add",
            "--key",
            "different",
            "--title",
            "Other todo",
        ])
        .output()
        .unwrap());
    error(
        Command::new(bin)
            .arg("--db")
            .arg(&other)
            .args(["bot", "worktree", "open", "--item", &item, "--dir"])
            .arg(&f.bot)
            .output()
            .unwrap(),
        "Base de todo différente",
    );
    assert!(!f.bot.join("chats").exists());
}

#[test]
fn malformed_delegations_are_bounded_and_do_not_starve_later_items() {
    let f = Fixture::new(false);
    for id in 1..=32 {
        f.item(&format!("old-{id}"));
    }
    let item = f.item("next");
    assert_eq!(item, "33");
    ok(f.bot(&["automation", "pause"]).output().unwrap());
    checked(
        f.bot(&[
            "worktree", "prepare", "--repo", "code", "--item", &item, "--prompt", "valid", "--json",
        ])
        .output()
        .unwrap(),
    );
    for id in 1..=32 {
        fs::write(
            f.work
                .join("project-worktrees/delegations")
                .join(format!("{id}.json")),
            "malformed",
        )
        .unwrap();
    }
    ok(f.bot(&["automation", "resume"]).output().unwrap());
    ok(f.bot(&["chat", "drain"]).output().unwrap());
    assert!(
        checked(f.bot(&["chat", "queue", "--json"]).output().unwrap())
            .as_array()
            .unwrap()
            .is_empty()
    );
    ok(f.bot(&["chat", "drain"]).output().unwrap());
    let queue = checked(f.bot(&["chat", "queue", "--json"]).output().unwrap());
    assert_eq!(queue.as_array().unwrap().len(), 1);
    assert_eq!(queue[0]["thread"], "task-wt-33");
    assert_eq!(queue[0]["status"], "succeeded");
}
