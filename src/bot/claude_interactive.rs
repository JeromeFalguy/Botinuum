use super::{
    Agent, BotConfig, Profile, PromptMode, Session, bot_tools, check_claude, launch::Launch,
    preamble, put_json, read_json, todo_mcp,
};
use crate::store::Result;
use std::{env, fs, io::ErrorKind, path::Path, process::Command};
use tempfile::{NamedTempFile, TempPath};
use uuid::Uuid;

/// Common launch flags for native and automated Claude turns. The returned
/// temporary files must be kept alive until the engine exits.
pub(super) fn configure(
    cmd: &mut Command,
    dir: &Path,
    launch: &Launch,
    db: &Path,
    config: &BotConfig,
    (state_path, id): (&Path, Uuid),
    settings: Option<&Path>,
) -> Result<(TempPath, NamedTempFile)> {
    let resume = state_path.is_file();
    let instructions = preamble(dir, &launch.work, db, config, state_path)?;
    let prompt_file: &Path = instructions.as_ref();
    let mut mcp_base = if config.profile == Profile::Dedicated {
        read_json(&dir.join("mcp.json"))?
    } else {
        serde_json::json!({"mcpServers": {}})
    };
    bot_tools::claude_servers(dir, config, &mut mcp_base)?;
    bot_tools::configure_env(cmd, config)?;
    let mcp_config = todo_mcp::claude_config(
        dir,
        db,
        &config.id,
        mcp_base,
        &super::task_decisions::thread_for_state(dir, state_path)?,
    )?;
    cmd.env("BOTINUUM_BOT", &config.id)
        .args(["--system-prompt-snapshot", "off"])
        .arg(match config.system_prompt_mode {
            PromptMode::Append => "--append-system-prompt-file",
            PromptMode::Replace => "--system-prompt-file",
        })
        .arg(std::path::absolute(prompt_file)?)
        .arg(if resume { "--resume" } else { "--session-id" })
        .arg(id.to_string());
    if config.profile == Profile::Dedicated {
        cmd.arg("--strict-mcp-config");
    }
    if config.protect_control {
        cmd.args(["--setting-sources", "user"]);
    }
    if let Some(settings) = settings {
        cmd.arg("--settings").arg(settings);
    }
    cmd.arg("--mcp-config")
        .arg(std::path::absolute(mcp_config.path())?)
        .arg("--allowedTools")
        .arg(bot_tools::claude_permissions(dir, config)?);
    if let Some(model) = &config.model {
        cmd.arg("--model").arg(model);
    }
    if let Some(effort) = &config.reasoning_effort {
        cmd.arg("--effort").arg(effort);
    }
    Ok((instructions, mcp_config))
}

pub(super) fn settings_path(dir: &Path, config: &BotConfig) -> Result<Option<std::path::PathBuf>> {
    if !config.protect_control {
        return Ok(None);
    }
    let path = dir.join("claude-settings.json");
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(path)),
        Ok(_) => Err("claude-settings.json doit être un fichier ordinaire.".into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Run the native terminal UI, not a headless turn. In particular the terminal
/// belongs to the engine, which presents its own permission and interrupt UI.
pub(super) fn interactive(
    dir: &Path,
    launch: &Launch,
    db: &Path,
    config: &BotConfig,
    state_path: &Path,
    session: &mut Option<Session>,
    observation: &super::native_permissions::Observation,
) -> Result<()> {
    let version = check_claude(launch)?;
    let resume = session.is_some();
    let next = Session {
        bot_id: config.id.clone(),
        agent: Agent::Claude,
        profile: config.profile,
        protect_control: config.protect_control,
        session_id: session.as_ref().map_or_else(Uuid::new_v4, |s| s.session_id),
        system_prompt_mode: config.system_prompt_mode,
    };
    let mut cmd = launch.command("claude");
    // Match the headless launch's prompt and MCP configuration, but deliberately
    // leave stdin/stdout/stderr inherited, omit --print, and let Claude's normal
    // interactive permission handling run. Botinuum owns the session lifecycle
    // and exclusive run lock, so never detach to a separate supervisor.
    cmd.env("CLAUDE_CODE_DISABLE_AGENT_VIEW", "1")
        .env("CLAUDE_CODE_DISABLE_BG_EXIT_HANDOFF", "1");
    let mut settings = match settings_path(dir, config)? {
        Some(path) => read_json(&path)?,
        None => serde_json::json!({}),
    };
    observation.claude_settings(&mut cmd, &mut settings, version)?;
    let mut settings_file = NamedTempFile::new_in(dir)?;
    serde_json::to_writer(settings_file.as_file_mut(), &settings)?;
    let _launch_files = configure(
        &mut cmd,
        dir,
        launch,
        db,
        config,
        (state_path, next.session_id),
        Some(settings_file.path()),
    )?;
    // Reserve the identity before starting the process, just as a wake does.
    // Once the engine starts, never silently switch the user's conversation.
    if !resume {
        put_json(state_path, &next)?;
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            if !resume {
                fs::remove_file(state_path)?;
            }
            return Err(format!("Impossible de démarrer Claude Code : {e}").into());
        }
    };
    let id = next.session_id;
    *session = Some(next);
    let status = child.wait()?;
    if !status.success() {
        return Err(format!("Claude Code a quitté avec le statut {status}.").into());
    }
    // Claude creates its persisted transcript only after the first message.
    // A clean exit without any transcript is not a conversation to resume.
    // Do not discard an older session or a failed/ambiguous launch.
    if !resume && !transcript_exists(dir, launch, config, id)? {
        fs::remove_file(state_path)?;
        *session = None;
    }
    Ok(())
}

fn transcript_exists(dir: &Path, launch: &Launch, config: &BotConfig, id: Uuid) -> Result<bool> {
    let config_dir = if config.profile == Profile::Dedicated {
        dir.join("profile/.claude")
    } else if let Some(path) = env::var_os("CLAUDE_CONFIG_DIR").filter(|p| !p.is_empty()) {
        launch.work.join(path)
    } else {
        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .ok_or("Impossible de déterminer le dossier de sessions Claude Code.")?;
        launch.work.join(home).join(".claude")
    };
    let projects = config_dir.join("projects");
    // Claude's documented storage layout is projects/<encoded-cwd>/<uuid>.jsonl.
    // Scan only this identifier in the first-level project dirs, never user
    // transcript contents. This also handles long encoded paths and custom
    // project directory names.
    let entries = match fs::read_dir(projects) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    let filename = format!("{id}.jsonl");
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_dir() && path.join(&filename).try_exists()? => {
                return Ok(true);
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(false)
}
