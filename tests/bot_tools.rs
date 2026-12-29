#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    env, fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CLAUDE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
id=
print=no
mcp=
promptfile=
allowed=
while [ $# -gt 0 ]; do
    case "$1" in
      --print) print=yes; shift ;;
      --session-id|--resume) id=$2; shift 2 ;;
      --append-system-prompt-file|--system-prompt-file) promptfile=$2; shift 2 ;;
      --mcp-config) mcp=$2; shift 2 ;;
      --allowedTools) allowed=$2; shift 2 ;;
      --strict-mcp-config) shift ;;
      --output-format|--system-prompt-snapshot|--permission-mode|--setting-sources|--settings) shift 2 ;;
      *) exit 99 ;;
    esac
done
cat "$mcp" > observed-mcp
cat "$promptfile" > observed-prompt
printf '%s\n' "$allowed" > observed-allowed
if [ "$print" = yes ]; then
    cat >/dev/null
    printf '{"type":"result","is_error":false,"session_id":"%s","result":"ok"}\n' "$id"
else
    mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
    touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
fi
"#;

struct Case {
    root: tempfile::TempDir,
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
        fs::write(root.path().join("claude"), CLAUDE).unwrap();
        fs::set_permissions(
            root.path().join("claude"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        fs::create_dir(root.path().join("shared-home")).unwrap();
        let case = Self { root, bot, work };
        ok(case
            .cli()
            .args([
                "bot",
                "init",
                "--agent",
                "claude",
                "--id",
                "sample",
                "--profile",
                profile,
                if protect {
                    "--protect-control"
                } else {
                    "--no-protect-control"
                },
                "--dir",
            ])
            .arg(&case.bot)
            .output()
            .unwrap());
        case
    }
    fn cli(&self) -> Command {
        let path = env::join_paths(
            std::iter::once(self.root.path().to_owned())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        cmd.env("PATH", path)
            .env("HOME", self.root.path())
            .env("CLAUDE_CONFIG_DIR", self.root.path().join("shared-home"))
            .env("MCP_TEST_SECRET", "fixture-sensitive-value");
        cmd
    }
    fn set_servers(&self, value: Value) {
        let path = self.bot.join("bot.json");
        let mut cfg = read_json(&path);
        cfg["mcpServers"] = value;
        fs::write(path, serde_json::to_string(&cfg).unwrap()).unwrap();
    }
    fn run(&self) -> Output {
        self.cli()
            .args(["bot", "run", "--prompt", "test", "--dir"])
            .arg(&self.bot)
            .output()
            .unwrap()
    }
    fn open(&self) -> Output {
        self.cli()
            .args(["bot", "chat", "open", "--dir"])
            .arg(&self.bot)
            .output()
            .unwrap()
    }
}
fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}
fn ok(out: Output) {
    assert!(
        out.status.success(),
        "stdout={} stderr={} status={:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        out.status.code().or(out.status.signal())
    );
}
fn failed(out: Output, msg: &str) {
    assert!(!out.status.success(), "unexpected success");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(msg),
        "{:?}",
        out
    );
}
fn servers() -> Value {
    json!({"my-tool": {"command": "sh", "args": ["-c", "test \"$API_TOKEN\" = fixture-sensitive-value && test -z \"$(env | grep '^BOTINUUM_MCP_' || true)\" && printf OK"],
        "envFrom": {"API_TOKEN": "MCP_TEST_SECRET"}}})
}

#[test]
fn claude_config_dedicated_preserves_legacy_todo_and_skills_without_approving_custom_tools() {
    let c = Case::new("dedicated", false);
    c.set_servers(servers());
    fs::write(
        c.bot.join("mcp.json"),
        r#"{"mcpServers":{"legacy":{"command":"cat"}}}"#,
    )
    .unwrap();
    for (name, marker) in [("zeta", "SKILL_Z"), ("alpha", "SKILL_A")] {
        let dir = c.bot.join("skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), marker).unwrap();
    }
    ok(c.run());
    let config_text = fs::read_to_string(c.work.join("observed-mcp")).unwrap();
    assert!(!config_text.contains("fixture-sensitive-value"));
    assert!(!config_text.contains("MCP_TEST_SECRET"));
    let cfg: Value = serde_json::from_str(&config_text).unwrap();
    let mcp = &cfg["mcpServers"];
    assert_eq!(mcp["legacy"]["command"], "cat");
    assert!(mcp.get("botinuum_todo").is_some());
    assert!(mcp.get("my-tool").is_none());
    let (native_name, proxy) = mcp
        .as_object()
        .unwrap()
        .iter()
        .find(|(name, _)| name.starts_with("btu_my-tool_"))
        .unwrap();
    assert!(
        native_name.len() <= 64
            && native_name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    );

    assert_eq!(proxy["command"], env!("CARGO_BIN_EXE_botinuum"));
    assert_eq!(proxy["args"][0], "mcp-proxy");
    let aliases = proxy["env"].as_object().unwrap();
    let alias = aliases.keys().next().unwrap();
    assert_eq!(aliases[alias], format!("${{{alias}}}"));
    // Run the actual configured proxy with the single selected alias. It must
    // see that value only in the actual server env, never in the proxy's argv.
    let mut command = c.cli();
    for arg in proxy["args"].as_array().unwrap() {
        command.arg(arg.as_str().unwrap());
    }
    let out = command
        .env(alias, "fixture-sensitive-value")
        .env("BOTINUUM_MCP_OTHER_ALIAS", "unrelated-fixture")
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"OK");
    ok(out);
    let allowed = fs::read_to_string(c.work.join("observed-allowed")).unwrap();
    assert!(allowed.contains("mcp__botinuum_todo__add"));
    assert!(!allowed.contains("my-tool"));
    let mut selected = servers();
    selected["my-tool"]["allowedTools"] = json!(["list"]);
    c.set_servers(selected);
    let mut stale = c.cli();
    for arg in proxy["args"].as_array().unwrap() {
        stale.arg(arg.as_str().unwrap());
    }
    failed(
        stale
            .env(alias, "fixture-sensitive-value")
            .output()
            .unwrap(),
        "configuration du serveur MCP a changé",
    );
    ok(c.run());
    let explicitly_allowed = fs::read_to_string(c.work.join("observed-allowed")).unwrap();
    let updated_config = read_json(&c.work.join("observed-mcp"));
    let (new_name, _) = updated_config["mcpServers"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(name, _)| name.starts_with("btu_my-tool_"))
        .unwrap();
    assert_ne!(
        native_name, new_name,
        "A changed approval policy must use a new native identity"
    );
    assert!(explicitly_allowed.contains(&format!("mcp__{new_name}__list")));
    assert!(!explicitly_allowed.contains(&format!("mcp__{new_name}__add")));
    assert!(!explicitly_allowed.contains("mcp__my-tool__list"));
    let prompt = fs::read_to_string(c.work.join("observed-prompt")).unwrap();
    assert!(prompt.find("SKILL_A").unwrap() < prompt.find("SKILL_Z").unwrap());
    // Native resume sees updated skills and the exact same common servers.
    fs::write(c.bot.join("skills/alpha/SKILL.md"), "UPDATED_SKILL").unwrap();
    ok(c.open());
    assert!(
        fs::read_to_string(c.work.join("observed-prompt"))
            .unwrap()
            .contains("UPDATED_SKILL")
    );
    let updated = read_json(&c.work.join("observed-mcp"));
    assert_eq!(updated["mcpServers"][new_name]["command"], proxy["command"]);
    assert_eq!(updated["mcpServers"][new_name]["env"], proxy["env"]);
    assert_ne!(updated["mcpServers"][new_name]["args"], proxy["args"]);
}

#[test]
fn invalid_servers_and_skills_are_refused_before_engine_launch() {
    let c = Case::new("shared", false);
    c.set_servers(json!({"botinuum_todo":{"command":"cat"}}));
    failed(c.run(), "réservé");
    c.set_servers(json!({"btu_reserved":{"command":"cat"}}));
    failed(c.run(), "réservé");
    c.set_servers(json!({"safe":{"command":"cat","allowedTools":["*"]}}));
    failed(c.run(), "allowedTools invalide");
    c.set_servers(json!({"safe":{"command":"cat", "envFrom":{"TOKEN":"MISSING_MCP_TEST_VAR"}}}));
    failed(c.run(), "MISSING_MCP_TEST_VAR");
    assert!(!c.bot.join("state.json").exists());
    c.set_servers(json!({}));
    fs::create_dir(c.bot.join("skills")).unwrap();
    symlink(c.root.path(), c.bot.join("skills/linked")).unwrap();
    failed(c.run(), "liens symboliques");
    fs::remove_file(c.bot.join("skills/linked")).unwrap();
    let skill = c.bot.join("skills/oversized");
    fs::create_dir(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "x".repeat(65_536)).unwrap();
    failed(c.run(), "dépassent 64 Kio");
    assert!(!c.bot.join("state.json").exists());
}

#[test]
fn dedicated_legacy_collision_is_refused() {
    let c = Case::new("dedicated", false);
    c.set_servers(servers());
    fs::write(
        c.bot.join("mcp.json"),
        r#"{"mcpServers":{"my-tool":{"command":"cat"}}}"#,
    )
    .unwrap();
    failed(c.run(), "doublon refusé");
}

#[test]
fn shared_claude_mcp_name_is_bound_to_directory_and_exact_configuration() {
    // Both bots deliberately have the same logical ID and MCP server name.
    // The chosen shared profile could contain an approval for mcp__my-tool__list.
    let a = Case::new("shared", false);
    let b = Case::new("shared", false);
    let mut value = servers();
    value["my-tool"]["allowedTools"] = json!(["list"]);
    for c in [&a, &b] {
        c.set_servers(value.clone());
        ok(c.run());
    }
    let names = [&a, &b].map(|c| {
        let config = read_json(&c.work.join("observed-mcp"));
        let name = config["mcpServers"]
            .as_object()
            .unwrap()
            .keys()
            .find(|name| name.starts_with("btu_my-tool_"))
            .unwrap()
            .clone();
        let allowed = fs::read_to_string(c.work.join("observed-allowed")).unwrap();
        assert!(allowed.contains(&format!("mcp__{name}__list")));
        assert!(!allowed.contains("mcp__my-tool__list"));
        name
    });
    assert_ne!(names[0], names[1]);
}
