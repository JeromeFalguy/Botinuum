#![cfg(target_os = "linux")]
use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::{TempDir, tempdir};

struct Fixture {
    root: TempDir,
    source: PathBuf,
    dest: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let source = root.path().join("orca-export");
        let dest = root.path().join("bots/reviewer");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::create_dir_all(source.join("skills/checklist")).unwrap();
        fs::write(
            source.join("SOUL.md"),
            "# Mission fictive\nRelire les MRs de démonstration.\n",
        )
        .unwrap();
        fs::write(
            source.join("MEMORY.md"),
            "# Mémoire\nLe projet fictif préfère les tests rapides.\n",
        )
        .unwrap();
        fs::write(
            source.join("skills/checklist/SKILL.md"),
            "# Checklist fictive\nRelire les tests.\n",
        )
        .unwrap();
        fs::write(source.join("skills/checklist/hook.sh"), "ne pas copier\n").unwrap();
        fs::write(source.join("credentials.json"), "ne pas copier\n").unwrap();
        fs::write(source.join("schedules.json"), serde_json::to_vec(&json!([
            {"id":"utc", "name":"UTC", "prompt":"Trier les MRs fictives", "cron":"* * * * *", "timezone":"UTC"},
            {"id":"paris", "name":"Paris", "prompt":"Rapport", "cron":"0 9 * * 1-5", "timezone":"Europe/Paris"},
            {"id":"unsupported", "prompt":"Rapport", "rrule":"FREQ=MONTHLY;BYHOUR=10;BYMINUTE=0", "timezone":"UTC"},
            {"id":"implicit", "prompt":"Rapport", "cron":"0 9 * * *"}
        ])).unwrap()).unwrap();
        Self { root, source, dest }
    }
    fn command(&self) -> Command {
        let path = env::join_paths(
            std::iter::once(self.root.path().to_path_buf())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        cmd.env("HOME", self.root.path())
            .env("PATH", path)
            .env("CLAUDE_CONFIG_DIR", self.root.path().join(".claude"))
            .arg("--db")
            .arg(self.root.path().join("items.sqlite"));
        cmd
    }
    fn import(&self, args: &[&str]) -> Output {
        self.command()
            .args(["bot", "import-orca", "--id", "reviewer", "--source"])
            .arg(&self.source)
            .arg("--dir")
            .arg(&self.dest)
            .args(args)
            .output()
            .unwrap()
    }
    fn preview(&self, args: &[&str]) -> Value {
        success(self.import(args))
    }
    fn apply(&self, preview: &Value, args: &[&str]) -> Output {
        let args = [
            args,
            &[
                "--apply",
                "--expect-revision",
                preview["revision"].as_str().unwrap(),
            ],
        ]
        .concat();
        self.import(&args)
    }
}
fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn read(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn prepared_folder_preview_confirm_and_paused_schedules() {
    let f = Fixture::new();
    let source_before = fs::read(f.source.join("schedules.json")).unwrap();
    let preview = f.preview(&[]);
    assert_eq!(preview["plan"]["protect_control"], true);
    assert_eq!(preview["plan"]["schedules"]["utc"]["rule"]["paused"], true);
    for id in ["paris", "unsupported", "implicit"] {
        assert!(preview["plan"]["schedules"][id]["rule"].is_null());
        assert!(preview["plan"]["schedules"][id]["manual_review"].is_string());
    }
    assert!(!f.dest.exists());
    let result = success(f.apply(&preview, &[]));
    assert_eq!(result["status"], "imported");
    let config = read(f.dest.join("bot.json"));
    assert_eq!(config["triggers"].as_object().unwrap().len(), 1);
    assert_eq!(config["triggers"]["utc"]["paused"], true);
    assert!(config.get("mcpServers").is_none());
    assert!(!f.dest.join("state.json").exists());
    assert_eq!(
        fs::read(f.dest.join("SOUL.md")).unwrap(),
        fs::read(f.source.join("SOUL.md")).unwrap()
    );
    assert_eq!(
        fs::read(f.dest.join("work/MEMORY.md")).unwrap(),
        fs::read(f.source.join("MEMORY.md")).unwrap()
    );
    assert_eq!(
        fs::read(f.dest.join("skills/checklist/SKILL.md")).unwrap(),
        fs::read(f.source.join("skills/checklist/SKILL.md")).unwrap()
    );
    assert!(!f.dest.join("skills/checklist/hook.sh").exists());
    assert!(!f.dest.join("credentials.json").exists());
    let history = success(
        Command::new(env!("CARGO_BIN_EXE_botinuum"))
            .args(["bot", "memory", "list", "--dir"])
            .arg(&f.dest)
            .output()
            .unwrap(),
    );
    assert_eq!(history.as_array().unwrap().len(), 1);
    let saved = success(
        Command::new(env!("CARGO_BIN_EXE_botinuum"))
            .args(["bot", "memory", "show", "--dir"])
            .arg(&f.dest)
            .args(["--id", history[0]["id"].as_str().unwrap()])
            .output()
            .unwrap(),
    );
    assert_eq!(
        saved["content"],
        fs::read_to_string(f.source.join("MEMORY.md")).unwrap()
    );
    assert_eq!(
        fs::read(f.source.join("schedules.json")).unwrap(),
        source_before
    );
    let manual = read(f.dest.join("orca-import-manual.json"));
    assert_eq!(manual["paris"]["source"]["timezone"], "Europe/Paris");
    // Every-minute rule must not wake a bot until explicitly resumed.
    let mut tick = f.command();
    // Dedicated protected bots require their own work DB, so no external --db.
    tick = Command::new(tick.get_program());
    success(
        tick.args(["bot", "scheduler", "tick", "--root"])
            .arg(f.dest.parent().unwrap())
            .arg("--json")
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read_dir(f.dest.join("runs")).unwrap().count(), 0);
    assert!(!f.apply(&preview, &[]).status.success());
}

#[test]
fn selection_and_exact_revision_change_refuse_without_writes() {
    let f = Fixture::new();
    let args = ["--include", "mission,skills", "--skill", "checklist"];
    let p = f.preview(&args);
    assert!(p["plan"]["memory"].is_null());
    assert!(p["plan"]["schedules"].as_object().unwrap().is_empty());
    assert!(!f.apply(&p, &[]).status.success());
    fs::write(f.source.join("SOUL.md"), "# Modified\n").unwrap();
    assert!(!f.apply(&p, &args).status.success());
    assert!(!f.dest.exists());
    let current = f.preview(&args);
    success(f.apply(&current, &args));
    assert!(
        fs::read_to_string(f.dest.join("work/MEMORY.md"))
            .unwrap()
            .contains("Ne conserve ici")
    );
    assert!(
        read(f.dest.join("bot.json"))["triggers"]
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert!(!f.dest.join("orca-import-manual.json").exists());
}

#[test]
fn native_sharing_v1_explicit_folder_and_manual_rules() {
    let f = Fixture::new();
    fs::create_dir(f.source.join("memory")).unwrap();
    fs::write(f.source.join("memory/prefs.md"), "Fictional memory").unwrap();
    fs::create_dir(f.source.join("dev.orca.bot-sharing")).unwrap();
    fs::write(f.source.join("dev.orca.bot-sharing/bot.json"),serde_json::to_vec(&json!({
        "schemaVersion":1,"name":"Fictional reviewer", "purpose":"Fictional review", "agentHint":"codex",
        "connectors":[{"kind":"github"}],"eventSuggestions":[],
        "skills":[{"name":"checklist"}],"memory":[{"topic":"prefs"}],
        "tools":[{"id":"tool-test","name":"ignored","url":"https://example.invalid/do-not-copy","headerNames":["Authorization"]}],
        "schedules":[
            {"id":"week","name":"Week","prompt":"Review","rrule":"FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=8;BYMINUTE=0","timezone":"UTC","results":"chat"},
            {"id":"local","name":"Local","prompt":"Review","rrule":"FREQ=DAILY;BYHOUR=9;BYMINUTE=0","timezone":"Europe/Paris","results":"chat"},
            {"id":"external","name":"External","prompt":"Review","rrule":"FREQ=DAILY;BYHOUR=9;BYMINUTE=0","timezone":"UTC","results":"slack-channel"}
        ]
    })).unwrap()).unwrap();
    let args = ["--format", "orca-sharing-v1"];
    let p = f.preview(&args);
    // Canonical nested manifest is required and dual manifests are refused.
    fs::write(f.source.join("bot.json"), "{}").unwrap();
    assert!(!f.import(&args).status.success());
    fs::remove_file(f.source.join("bot.json")).unwrap();
    assert_eq!(
        p["plan"]["schedules"]["week"]["rule"]["schedule"]["cron"],
        "0 8 * * 1,3"
    );
    assert!(p["plan"]["schedules"]["local"]["rule"].is_null());
    assert!(p["plan"]["schedules"]["external"]["rule"].is_null());
    assert!(
        p["plan"]["memory"]
            .as_str()
            .unwrap()
            .contains("## prefs\n\nFictional memory")
    );
    assert!(!p.to_string().contains("do-not-copy"));
    success(f.apply(&p, &args));
    assert_eq!(read(f.dest.join("bot.json"))["agent"], "claude");
    assert_eq!(
        read(f.dest.join("bot.json"))["triggers"]
            .as_object()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn linked_documents_and_ancestors_refused_and_existing_empty_destination_preserved() {
    let f = Fixture::new();
    let other = f.root.path().join("other.md");
    fs::write(&other, "do not import").unwrap();
    let mission = f.source.join("SOUL.md");
    fs::remove_file(&mission).unwrap();
    symlink(&other, &mission).unwrap();
    assert!(!f.import(&[]).status.success());
    fs::remove_file(&mission).unwrap();
    fs::hard_link(&other, &mission).unwrap();
    assert!(!f.import(&[]).status.success());
    fs::remove_file(&mission).unwrap();
    fs::write(&mission, "# Export\n").unwrap();
    let p = f.preview(&[]);
    fs::create_dir(&f.dest).unwrap();
    assert!(!f.apply(&p, &[]).status.success());
    assert_eq!(fs::read_dir(&f.dest).unwrap().count(), 0);
    fs::remove_dir(&f.dest).unwrap();
    let linked = f.root.path().join("linked");
    symlink(&f.source, &linked).unwrap();
    assert!(
        !f.command()
            .args(["bot", "import-orca", "--id", "reviewer", "--source"])
            .arg(&linked)
            .arg("--dir")
            .arg(&f.dest)
            .output()
            .unwrap()
            .status
            .success()
    );
    let inside = f.source.join("new");
    assert!(
        !f.command()
            .args(["bot", "import-orca", "--id", "reviewer", "--source"])
            .arg(&f.source)
            .arg("--dir")
            .arg(&inside)
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!inside.exists());
}

#[test]
fn fictional_mr_bot_manual_wake_with_fake_claude_and_todo() {
    let f = Fixture::new();
    let engine = f.root.path().join("claude");
    fs::write(
        &engine,
        r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
id=
while [ $# -gt 0 ]; do
  case "$1" in --resume|--session-id) id=$2; shift;; esac
  shift
done
cat >/dev/null
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Fictional MR review"}\n' "$id"
"#,
    )
    .unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o700)).unwrap();
    let args = ["--profile", "shared"];
    let preview = f.preview(&args);
    success(f.apply(&preview, &args));
    let _created = success(
        f.command()
            .args([
                "--bot",
                "reviewer",
                "add",
                "--key",
                "demo-mr-1",
                "--title",
                "Relire MR fictive",
                "--json",
            ])
            .output()
            .unwrap(),
    );
    let todo = success(
        f.command()
            .args(["--bot", "reviewer", "list", "--json"])
            .output()
            .unwrap(),
    );
    assert!(todo.to_string().contains("Relire MR fictive"));
    let run = success(
        f.command()
            .args(["bot", "run", "--dir"])
            .arg(&f.dest)
            .args(["--prompt", "Démo seulement", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(run["response"], "Fictional MR review");
    assert_eq!(
        read(f.dest.join("bot.json"))["triggers"]["utc"]["paused"],
        true
    );
}
