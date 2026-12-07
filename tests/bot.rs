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
test "$1 $2 $3 $4 $5 $6" = '--print --output-format json --system-prompt-snapshot off --append-system-prompt-file'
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
