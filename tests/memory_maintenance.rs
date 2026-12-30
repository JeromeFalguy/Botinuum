#![cfg(unix)]
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;

const RULE: &str = "botinuum-memory-maintenance";
const OLD: &str = "# Mémoire\n\nPréférence durable : revue par criticité.\nPréférence durable : revue par criticité.\n";
const NEW: &str = "# Mémoire\n\nPréférence durable : revue par criticité.\n";

struct Fixture {
    temp: TempDir,
    dir: PathBuf,
    memory: PathBuf,
}
impl Fixture {
    fn new(agent: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("bot");
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let script = if agent == "claude" {
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '2.1.353 (Claude Code)'; exit 0; fi\nINPUT=$(cat)\ncase \"$INPUT\" in *'PRIVATE-MISSION-SENTINEL'*) exit 7;; esac\ncase \"$INPUT\" in *'revue par criticité'*) ;; *) exit 8;; esac\nprintf '%s\\n' '{}'\n",
                serde_json::json!({"type":"result","is_error":false,"result":NEW})
            )
        } else {
            format!(
                "#!/bin/sh\nif [ \"$1\" = mcp ]; then echo '[]'; exit 0; fi\nINPUT=$(cat)\ncase \"$INPUT\" in *'PRIVATE-MISSION-SENTINEL'*) exit 7;; esac\ncase \"$INPUT\" in *'revue par criticité'*) ;; *) exit 8;; esac\nprintf '%s\\n' '{}' '{{\"type\":\"turn.completed\"}}'\n",
                serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":NEW}})
            )
        };
        let exe = bin.join(agent);
        fs::write(&exe, script).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let mut f = Self {
            temp,
            dir: dir.clone(),
            memory: dir.join("MEMORY.md"),
        };
        f.ok(&[
            "bot",
            "init",
            "--dir",
            dir.to_str().unwrap(),
            "--id",
            "review",
            "--agent",
            agent,
            "--profile",
            "dedicated",
            "--no-protect-control",
        ]);
        f.memory = dir.join("MEMORY.md");
        fs::write(&f.memory, OLD).unwrap();
        fs::write(dir.join("SOUL.md"), "PRIVATE-MISSION-SENTINEL").unwrap();
        f
    }
    fn command(&self, args: &[&str]) -> Output {
        let path = format!(
            "{}:{}",
            self.temp.path().join("bin").display(),
            std::env::var("PATH").unwrap()
        );
        Command::new(env!("CARGO_BIN_EXE_botinuum"))
            .args(args)
            .env("PATH", path)
            .output()
            .unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let result = self.command(args);
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }
    fn op(&self, sub: &str, tail: &[&str]) -> String {
        let mut args = vec![
            "bot",
            "memory-maintenance",
            sub,
            "--dir",
            self.dir.to_str().unwrap(),
        ];
        args.extend_from_slice(tail);
        self.ok(&args)
    }
    fn op_fails(&self, sub: &str, tail: &[&str]) {
        let mut args = vec![
            "bot",
            "memory-maintenance",
            sub,
            "--dir",
            self.dir.to_str().unwrap(),
        ];
        args.extend_from_slice(tail);
        assert!(!self.command(&args).status.success());
    }
    fn generate(&self) -> String {
        let raw = self.ok(&[
            "bot",
            "automation",
            "run",
            "--dir",
            self.dir.to_str().unwrap(),
            "--trigger",
            RULE,
            "--json",
        ]);
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["mode"], "memory-maintenance");
        assert_eq!(v["status"], "succeeded");
        assert!(v["session_id"].is_null());
        v["id"].as_str().unwrap().into()
    }
    fn preview(&self, id: &str) -> Value {
        serde_json::from_str(&self.op("preview", &["--id", id])).unwrap()
    }
}

#[test]
fn reviewed_maintenance_does_not_change_live_memory_before_confirmation() {
    for agent in ["claude", "codex"] {
        let f = Fixture::new(agent);
        f.op("enable", &["--cron", "* * * * *"]);
        let id = f.generate();
        assert_eq!(fs::read_to_string(&f.memory).unwrap(), OLD);
        assert!(!f.dir.join("state.json").exists());
        let p = f.preview(&id);
        assert_eq!(p["before"], OLD);
        assert_eq!(p["after"], NEW);
        let revision = p["revision"].as_str().unwrap();
        f.op_fails("apply", &["--id", &id, "--expect", "wrong"]);
        f.generate();
        let list: Value = serde_json::from_str(&f.op("list", &[])).unwrap();
        assert_eq!(list.as_array().unwrap().len(), 1);
        let decisions: Value =
            serde_json::from_str(&f.ok(&["bot", "decisions", "--dir", f.dir.to_str().unwrap()]))
                .unwrap();
        assert_eq!(decisions[0]["memory_proposals"][0]["id"], id);
        let prune: Value = serde_json::from_str(&f.op("prune", &["--keep", "0"])).unwrap();
        assert_eq!(prune["remove"].as_array().unwrap().len(), 0);
        f.op("apply", &["--id", &id, "--expect", revision]);
        assert_eq!(fs::read_to_string(&f.memory).unwrap(), NEW);
        let list: Value = serde_json::from_str(&f.op("list", &[])).unwrap();
        assert_eq!(list[0]["status"], "applied");
        let list: Value = serde_json::from_str(&f.ok(&[
            "bot",
            "memory",
            "list",
            "--dir",
            f.dir.to_str().unwrap(),
        ]))
        .unwrap();
        assert_eq!(list.as_array().unwrap().len(), 3);
        let purge: Value = serde_json::from_str(&f.op("prune", &["--keep", "0"])).unwrap();
        assert_eq!(purge["remove"][0]["id"], id);
        f.op_fails("prune", &["--keep", "0", "--apply", "--expect", "stale"]);
        f.op(
            "prune",
            &[
                "--keep",
                "0",
                "--apply",
                "--expect",
                purge["expect"].as_str().unwrap(),
            ],
        );
        let list: Value = serde_json::from_str(&f.op("list", &[])).unwrap();
        assert!(list.as_array().unwrap().is_empty());
    }
}

#[test]
fn stale_maintenance_requires_rejection_and_scheduler_creates_proposal() {
    let f = Fixture::new("claude");
    f.op("enable", &["--cron", "* * * * *"]);
    // Simulate the scheduler's first observation. Pause/resume existing controls
    // remain the same for the reserved routine as for any other trigger.
    assert!(!f.dir.join("scheduler.json").exists());
    f.ok(&[
        "bot",
        "scheduler",
        "tick",
        "--root",
        f.temp.path().to_str().unwrap(),
        "--json",
    ]);
    let list: Value = serde_json::from_str(&f.op("list", &[])).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    let id = list[0]["id"].as_str().unwrap();
    let p = f.preview(id);
    let rev = p["revision"].as_str().unwrap();
    fs::write(
        &f.memory,
        format!("{OLD}\nNouvelle préférence du propriétaire.\n"),
    )
    .unwrap();
    f.op_fails("apply", &["--id", id, "--expect", rev]);
    assert!(
        fs::read_to_string(&f.memory)
            .unwrap()
            .contains("Nouvelle préférence")
    );
    assert_eq!(f.preview(id)["stale"], true);
    f.op("reject", &["--id", id, "--expect", rev]);
    assert_eq!(f.preview(id)["status"], "rejected");
}

#[test]
fn oversized_maintenance_rule_keeps_valid_config_unchanged() {
    let f = Fixture::new("claude");
    let path = f.dir.join("bot.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    // Existing valid triggers and whitespace near the reader limit; use a
    // large prompt in two valid rules, then calibrate exact pretty JSON bytes.
    config["triggers"] = serde_json::json!({"first":{"type":"schedule","prompt":"a".repeat(32_400)},"second":{"type":"schedule","prompt":"b".repeat(32_400)}});
    let empty_len = serde_json::to_vec_pretty(&config).unwrap().len();
    let extra = 65_441usize.checked_sub(empty_len + 1).unwrap();
    config["triggers"]["second"]["prompt"] = serde_json::json!("b".repeat(32_400 + extra));
    let mut before = serde_json::to_vec_pretty(&config).unwrap();
    before.push(b'\n');
    assert_eq!(before.len(), 65_441);
    fs::write(&path, &before).unwrap();
    f.ok(&["bot", "status", "--dir", f.dir.to_str().unwrap(), "--json"]);
    f.op_fails("enable", &["--cron", "* * * * *"]);
    assert_eq!(fs::read(&path).unwrap(), before);
    f.ok(&["bot", "status", "--dir", f.dir.to_str().unwrap(), "--json"]);
    assert!(!f.dir.join("scheduler.json").exists());
}

#[test]
fn changing_memory_cron_preserves_configured_pause() {
    let f = Fixture::new("claude");
    f.op("enable", &["--cron", "0 6 * * 0"]);
    let path = f.dir.join("bot.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["triggers"][RULE]["paused"] = serde_json::json!(true);
    fs::write(&path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    f.op("enable", &["--cron", "* * * * *"]);
    let config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(config["triggers"][RULE]["paused"], true);
    f.ok(&[
        "bot",
        "scheduler",
        "tick",
        "--root",
        f.temp.path().to_str().unwrap(),
        "--json",
    ]);
    assert!(fs::read_dir(f.dir.join("runs")).unwrap().next().is_none());
}
