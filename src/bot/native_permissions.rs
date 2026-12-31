//! Observe native permission prompts without taking part in the decision.
use crate::store::Result;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

const DIR_ENV: &str = "BOTINUUM_NATIVE_PERMISSION_DIR";
const BIN_ENV: &str = "BOTINUUM_NATIVE_PERMISSION_BIN";
const HOOK_LIMIT: u64 = 1024 * 1024;
const STATE_LIMIT: u64 = 16 * 1024;
const MAX_PENDING: usize = 32;
const STATE: &str = "pending.json";
const LOCK: &str = ".lock";

#[cfg(windows)]
const CODEX_HOOK: &str = r#""%BOTINUUM_NATIVE_PERMISSION_BIN%" native-permission-hook"#;
#[cfg(not(windows))]
const CODEX_HOOK: &str = CLAUDE_BASH_HOOK;
#[cfg(not(windows))]
const CLAUDE_BASH_HOOK: &str = r#""$BOTINUUM_NATIVE_PERMISSION_BIN" native-permission-hook"#;

const COMMON_EVENTS: &[&str] = &[
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "SessionEnd",
    "UserPromptSubmit",
];
const CLAUDE_EVENTS: &[&str] = &["PostToolUseFailure", "StopFailure"];
const CLAUDE_INTERRUPT_VERSION: (u32, u32, u32) = (2, 1, 335);

pub(super) struct Observation(PathBuf);

fn directory(work: &Path, run_id: Uuid) -> PathBuf {
    work.join(format!(".botinuum-native-{run_id}"))
}

impl Observation {
    pub(super) fn start(work: &Path, run_id: Uuid) -> Result<Self> {
        let path = directory(work, run_id);
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path)?;
        Ok(Self(path))
    }

    fn configure_env(&self, cmd: &mut Command) -> Result<()> {
        cmd.env(DIR_ENV, &self.0).env(BIN_ENV, env::current_exe()?);
        Ok(())
    }

    pub(super) fn claude_settings(
        &self,
        cmd: &mut Command,
        settings: &mut Value,
        version: (u32, u32, u32),
    ) -> Result<()> {
        self.configure_env(cmd)?;
        let settings = settings
            .as_object_mut()
            .ok_or("Objet de paramètres Claude attendu.")?;
        let hooks = settings
            .entry("hooks")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("Objet de hooks Claude attendu.")?;
        #[cfg(windows)]
        let command = json!({
            "type":"command", "shell":"powershell", "timeout":5,
            "command":"& $env:BOTINUUM_NATIVE_PERMISSION_BIN native-permission-hook"
        });
        #[cfg(not(windows))]
        let command = json!({"type":"command","command":CLAUDE_BASH_HOOK,"timeout":2});
        let mut events = [COMMON_EVENTS, CLAUDE_EVENTS].concat();
        if version >= CLAUDE_INTERRUPT_VERSION {
            events.push("Interrupt");
        }
        for event in events {
            hooks
                .entry(event)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or("Liste de hooks Claude attendue.")?
                .push(json!({"hooks":[command]}));
        }
        Ok(())
    }

    pub(super) fn codex_hooks(&self, cmd: &mut Command) -> Result<()> {
        self.configure_env(cmd)?;
        let command = serde_json::to_string(CODEX_HOOK)?;
        for event in COMMON_EVENTS {
            cmd.arg("-c").arg(format!(
                "hooks.{event}=[{{hooks=[{{type=\"command\",command={command},timeout=2}}]}}]"
            ));
        }
        Ok(())
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Serialize, Deserialize)]
struct Pending {
    key: u64,
    tool: String,
}

fn checked_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn load(path: &Path) -> Result<Vec<Pending>> {
    if !checked_dir(path) {
        return Ok(Vec::new());
    }
    let path = path.join(STATE);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Ok(Vec::new()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(Vec::new());
    }
    let mut bytes = Vec::new();
    file.take(STATE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn pending_tools(work: &Path, run_id: Uuid) -> Vec<String> {
    load(&directory(work, run_id))
        .unwrap_or_default()
        .into_iter()
        .take(MAX_PENDING)
        .map(|pending| crate::visible(&pending.tool.chars().take(100).collect::<String>()))
        .collect()
}

fn request_key(tool: &str, input: &Value) -> Result<u64> {
    let mut input = input.clone();
    if let Some(fields) = input.as_object_mut() {
        // Codex can attach this explanation only to the permission hook.
        fields.remove("description");
    }
    let mut state = DefaultHasher::new();
    tool.hash(&mut state);
    serde_json::to_vec(&input)?.hash(&mut state);
    Ok(state.finish())
}

fn record(path: &Path, event: &Value) -> Result<()> {
    if !checked_dir(path) {
        return Ok(());
    }
    let mut lock_options = fs::OpenOptions::new();
    lock_options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        lock_options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let lock = lock_options.open(path.join(LOCK))?;
    if !lock.metadata()?.is_file() {
        return Ok(());
    }
    FileExt::lock_exclusive(&lock)?;

    let mut pending = load(path).unwrap_or_default();
    match event["hook_event_name"].as_str() {
        Some("PermissionRequest" | "PostToolUse" | "PostToolUseFailure") => {
            let Some(tool) = event["tool_name"].as_str().filter(|name| !name.is_empty()) else {
                return Ok(());
            };
            let key = request_key(tool, &event["tool_input"])?;
            pending.retain(|p| p.key != key);
            if event["hook_event_name"] == "PermissionRequest" && pending.len() < MAX_PENDING {
                pending.push(Pending {
                    key,
                    tool: tool.chars().take(100).collect(),
                });
            }
        }
        Some("Interrupt" | "StopFailure" | "Stop" | "SessionEnd" | "UserPromptSubmit") => {
            pending.clear();
        }
        _ => return Ok(()),
    }
    super::put_json(&path.join(STATE), &pending)
}

pub(crate) fn hook() {
    let Some(path) = env::var_os(DIR_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    else {
        return;
    };
    let mut input = Vec::new();
    if std::io::stdin()
        .take(HOOK_LIMIT + 1)
        .read_to_end(&mut input)
        .is_err()
        || input.len() as u64 > HOOK_LIMIT
    {
        return;
    }
    if let Ok(event) = serde_json::from_slice(&input) {
        let _ = record(&path, &event);
    }
    // Both engines interpret a quiet successful hook as no decision.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_requests_are_visible_during_the_turn_and_never_store_tool_arguments() {
        let work = tempfile::tempdir().unwrap();
        let run_id = Uuid::new_v4();
        let observer = Observation::start(work.path(), run_id).unwrap();
        for (tool, marker) in [("Bash", "private-argument"), ("Write", "other-argument")] {
            record(
                &observer.0,
                &json!({
                    "hook_event_name":"PermissionRequest","tool_name":tool,
                    "tool_input":{"path":marker,"description":"optional reason"}
                }),
            )
            .unwrap();
        }
        assert_eq!(pending_tools(work.path(), run_id), ["Bash", "Write"]);
        let saved = fs::read_to_string(observer.0.join(STATE)).unwrap();
        assert!(!saved.contains("private-argument") && !saved.contains("optional reason"));

        record(&observer.0, &json!({
            "hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"path":"private-argument"}
        })).unwrap();
        assert_eq!(pending_tools(work.path(), run_id), ["Write"]);
        record(&observer.0, &json!({"hook_event_name":"Stop"})).unwrap();
        assert!(pending_tools(work.path(), run_id).is_empty());
        drop(observer);
        assert!(!directory(work.path(), run_id).exists());
    }
}
