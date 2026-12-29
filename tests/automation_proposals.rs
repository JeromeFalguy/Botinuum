#![cfg(unix)]
use fs2::FileExt;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio},
};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_botinuum");

struct Fixture {
    _tmp: TempDir,
    bot: PathBuf,
    work: PathBuf,
    config: PathBuf,
    marker: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let bot = tmp.path().join("bot");
        ok(Command::new(BIN)
            .args([
                "bot",
                "init",
                "--id",
                "review",
                "--profile",
                "dedicated",
                "--dir",
            ])
            .arg(&bot)
            .output()
            .unwrap());
        Self {
            work: bot.join("work"),
            config: bot.join("bot.json"),
            marker: tmp.path().join("executed"),
            bot,
            _tmp: tmp,
        }
    }

    fn proposal(&self, name: &str) -> Value {
        json!({
            "name":name,
            "trigger":{
                "type":"schedule",
                "prompt":"Prepare today's review.",
                "schedule":{"cron":"0 9 * * *","timezone":"UTC"},
                "thread":{"type":"new"},
                "preCheck":{"type":"command","command":"/bin/sh","args":["-c",format!("touch {}", self.marker.display())],"timeoutSeconds":5},
                "destination":{"type":"notification"}
            }
        })
    }

    fn owner(&self, action: &str, args: &[&str]) -> Output {
        Command::new(BIN)
            .args(["bot", "automation-proposal", action, "--dir"])
            .arg(&self.bot)
            .args(args)
            .output()
            .unwrap()
    }

    fn preview(&self, id: &str) -> Value {
        parsed(self.owner("preview", &["--id", id]))
    }

    fn draft_file(&self, id: &str) -> PathBuf {
        self.work
            .join("automation-proposals")
            .join(format!("{id}.json"))
    }

    fn mcp(&self, scoped: bool, bot: &str) -> Mcp {
        Mcp::new(
            &self.work.join("items.sqlite"),
            bot,
            scoped.then_some(&self.bot),
        )
    }
}

fn ok(out: Output) -> Output {
    assert!(
        out.status.success(),
        "status={}\nstdout={}\nstderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}
fn parsed(out: Output) -> Value {
    serde_json::from_slice(&ok(out).stdout).unwrap()
}

struct Mcp {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u64,
}
impl Mcp {
    fn new(db: &Path, bot: &str, dir: Option<&Path>) -> Self {
        let mut cmd = Command::new(BIN);
        cmd.arg("--db").arg(db).args(["--bot", bot, "todo-mcp"]);
        if let Some(dir) = dir {
            cmd.arg("--dir").arg(dir);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            id: 0,
        }
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        writeln!(
            self.input.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params})
        )
        .unwrap();
        let mut response = String::new();
        self.output.read_line(&mut response).unwrap();
        let v: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(v["id"], self.id);
        v["result"].clone()
    }

    fn propose(&mut self, payload: &Value) -> Value {
        self.rpc(
            "tools/call",
            json!({"name":"propose_automation","arguments":payload}),
        )
    }
}
impl Drop for Mcp {
    fn drop(&mut self) {
        self.input.take();
        assert!(self.child.wait().unwrap().success());
    }
}
fn draft_id(result: Value) -> String {
    assert_eq!(result["isError"], false, "{result}");
    let payload: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["status"], "pending_confirmation");
    payload["id"].as_str().unwrap().to_owned()
}

#[test]
fn scoped_mcp_proposal_is_draft_only_and_confirmation_is_exact() {
    let f = Fixture::new();
    let original = fs::read(&f.config).unwrap();
    let mut mcp = f.mcp(true, "review");
    let tools = mcp.rpc("tools/list", json!({}));
    let tools = tools["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "propose_automation")
    );
    assert!(!tools.iter().any(|tool| tool["name"] == "apply_automation"));
    let id = draft_id(mcp.propose(&f.proposal("daily")));
    assert_eq!(fs::read(&f.config).unwrap(), original);
    assert!(!f.marker.exists());
    assert!(f.draft_file(&id).is_file());

    let rows = parsed(f.owner("list", &[]));
    assert_eq!(rows[0]["id"], id);
    let first = f.preview(&id);
    assert_eq!(first["name"], "daily");
    assert_eq!(first["trigger"]["prompt"], "Prepare today's review.");
    let revision = first["revision"].as_str().unwrap();
    assert_eq!(revision.len(), 64);

    let mut draft: Value = serde_json::from_slice(&fs::read(f.draft_file(&id)).unwrap()).unwrap();
    draft["trigger"]["prompt"] = json!("SUPERSEDED");
    fs::write(f.draft_file(&id), serde_json::to_vec(&draft).unwrap()).unwrap();
    let stale = f.owner("apply", &["--id", &id, "--expect", revision]);
    assert!(!stale.status.success());
    assert_eq!(fs::read(&f.config).unwrap(), original);

    let second = f.preview(&id);
    let revision = second["revision"].as_str().unwrap();
    let mut config: Value = serde_json::from_slice(&original).unwrap();
    config["model"] = json!("claude-sonnet-4-6");
    fs::write(&f.config, serde_json::to_vec(&config).unwrap()).unwrap();
    assert!(
        !f.owner("apply", &["--id", &id, "--expect", revision])
            .status
            .success()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&f.config).unwrap()).unwrap(),
        config
    );

    let third = f.preview(&id);
    let revision = third["revision"].as_str().unwrap();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(f.bot.join(".run.lock"))
        .unwrap();
    lock.lock_exclusive().unwrap();
    assert!(
        !f.owner("apply", &["--id", &id, "--expect", revision])
            .status
            .success()
    );
    drop(lock);

    assert_eq!(
        parsed(f.owner("apply", &["--id", &id, "--expect", revision]))["status"],
        "registered"
    );
    config["triggers"]["daily"] = third["trigger"].clone();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&f.config).unwrap()).unwrap(),
        config
    );
    assert!(
        !f.marker.exists(),
        "Confirmation must not immediately launch a command"
    );
    assert!(
        !f.owner("apply", &["--id", &id, "--expect", revision])
            .status
            .success()
    );
    assert_eq!(
        mcp.propose(&f.proposal("daily"))["isError"],
        true,
        "Existing trigger must not be overwritten"
    );
}

#[test]
fn proposal_scope_validation_and_symlink_refusal() {
    let f = Fixture::new();
    let original = fs::read(&f.config).unwrap();
    let mut standalone = f.mcp(false, "review");
    assert_eq!(
        standalone.rpc("tools/list", json!({}))["tools"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(standalone.propose(&f.proposal("daily"))["isError"], true);
    let mut wrong_bot = f.mcp(true, "other");
    assert_eq!(wrong_bot.propose(&f.proposal("daily"))["isError"], true);
    let mut mcp = f.mcp(true, "review");
    let mut input = f.proposal("../escape");
    assert_eq!(mcp.propose(&input)["isError"], true);
    input["name"] = json!("daily");
    input["dir"] = json!("/some/other/bot");
    assert_eq!(mcp.propose(&input)["isError"], true);
    input.as_object_mut().unwrap().remove("dir");
    input["trigger"]["schedule"]["cron"] = json!("not-cron");
    assert_eq!(mcp.propose(&input)["isError"], true);
    input = f.proposal("daily");
    input["trigger"]["prompt"] = json!("misleading\u{202e}");
    assert_eq!(mcp.propose(&input)["isError"], true);
    let outside = f._tmp.path().join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, f.work.join("automation-proposals")).unwrap();
    assert_eq!(mcp.propose(&f.proposal("daily"))["isError"], true);
    assert!(fs::read_dir(&outside).unwrap().next().is_none());
    fs::remove_file(f.work.join("automation-proposals")).unwrap();
    let id = draft_id(mcp.propose(&f.proposal("daily")));
    let draft = f.draft_file(&id);
    fs::rename(&draft, outside.join("draft")).unwrap();
    symlink(outside.join("draft"), &draft).unwrap();
    assert!(!f.owner("preview", &["--id", &id]).status.success());
    fs::remove_file(draft).unwrap();
    let id = draft_id(mcp.propose(&f.proposal("daily")));
    let revision = f.preview(&id)["revision"].as_str().unwrap().to_owned();
    assert_eq!(
        parsed(f.owner("reject", &["--id", &id, "--expect", &revision]))["status"],
        "rejected"
    );
    assert!(!f.draft_file(&id).exists());
    assert_eq!(fs::read(&f.config).unwrap(), original);
}
