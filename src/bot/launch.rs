use super::{Agent, BotConfig, Profile};
use crate::store::Result;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(target_os = "linux")]
mod seccomp;

pub(super) struct Launch {
    pub(super) work: PathBuf,
    pub(super) cwd: PathBuf,
    pub(super) workspace_git_dir: Option<PathBuf>,
    home: Option<PathBuf>,
    agent: Agent,
    #[cfg(unix)]
    run_lock: Option<std::sync::Arc<fs::File>>,
    #[cfg(target_os = "linux")]
    guard: Option<linux::Ruleset>,
}

pub(super) fn child_dir(root: &Path, name: &str) -> Result<PathBuf> {
    let path = root.join(name);
    if !fs::symlink_metadata(&path)?.is_dir() {
        return Err(format!("{} doit être un dossier et non un lien.", path.display()).into());
    }
    Ok(path)
}

fn engine_home(agent: Agent) -> (&'static str, &'static str) {
    match agent {
        Agent::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        Agent::Codex => ("CODEX_HOME", ".codex"),
    }
}

impl Launch {
    pub(super) fn prepare(
        root: &Path,
        work: PathBuf,
        config: &BotConfig,
        #[cfg_attr(not(target_os = "linux"), allow(unused_variables))] for_login: bool,
    ) -> Result<Self> {
        let (key, default) = engine_home(config.agent);
        let home = if config.profile == Profile::Dedicated {
            let home = child_dir(root, "profile")?;
            child_dir(&home, default)?;
            Some(home)
        } else {
            None
        };
        #[cfg(not(target_os = "linux"))]
        if config.protect_control {
            return Err(
                "La protection des écritures nécessite Linux ou WSL2 avec Landlock.".into(),
            );
        }
        #[cfg(target_os = "linux")]
        let guard = if config.protect_control {
            let profile = if let Some(home) = &home {
                home.clone()
            } else {
                let profile = match env::var_os(key).filter(|s| !s.is_empty()) {
                    Some(p) => PathBuf::from(p),
                    None => PathBuf::from(
                        env::var_os("HOME").ok_or("HOME absent pour le profil partagé.")?,
                    )
                    .join(default),
                };
                if !profile.is_absolute() {
                    return Err("Le profil moteur partagé doit avoir un chemin absolu.".into());
                }
                let profile = profile.canonicalize().map_err(|e| {
                    format!("Profil moteur partagé introuvable (connecte d’abord le moteur) : {e}")
                })?;
                if root.starts_with(&profile) || profile.starts_with(root) {
                    return Err("Le profil moteur partagé doit être hors du dossier du bot.".into());
                }
                profile
            };
            child_dir(&work, "tmp")?;
            let mut writable = vec![work.clone()];
            if config.agent == Agent::Claude && !for_login {
                use std::os::unix::fs::DirBuilderExt;

                let config_dir = if home.is_some() {
                    profile.join(default)
                } else {
                    profile
                };
                // Wake processes may save transcripts and runtime data. Settings,
                // credentials and extensions live outside these directories.
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                for name in [
                    "projects",
                    "debug",
                    "session-env",
                    "sessions",
                    "todos",
                    "tasks",
                ] {
                    match builder.create(config_dir.join(name)) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error.into()),
                    }
                    writable.push(child_dir(&config_dir, name)?);
                }
            } else if config.agent == Agent::Codex && home.is_some() && !for_login {
                // A switched bot can now have both engines' profiles under the
                // same HOME. Do not grant the current model write access to
                // inactive Claude credentials/configuration or transcripts.
                // Keep Codex's own home and the configured XDG runtime dirs.
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = fs::DirBuilder::new();
                builder.mode(0o700);
                let ensure = |parent: &Path, name: &str| -> Result<PathBuf> {
                    match builder.create(parent.join(name)) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error.into()),
                    }
                    child_dir(parent, name)
                };
                writable.push(child_dir(&profile, default)?);
                writable.push(ensure(&profile, ".config")?);
                writable.push(ensure(&profile, ".cache")?);
                let local = ensure(&profile, ".local")?;
                writable.push(ensure(&local, "share")?);
                writable.push(ensure(&local, "state")?);
            } else {
                writable.push(profile);
            }
            let ruleset = linux::Ruleset::new(&writable)
                .map_err(|e| format!("Protection Landlock indisponible : {e}"))?;
            ruleset.report_mode();
            Some(ruleset)
        } else {
            None
        };
        Ok(Self {
            cwd: work.clone(),
            workspace_git_dir: None,
            work,
            home,
            agent: config.agent,
            #[cfg(unix)]
            run_lock: None,
            #[cfg(target_os = "linux")]
            guard,
        })
    }

    /// Switch the engine cwd, not the Landlock writable policy or bot todo.
    /// The caller has verified the workspace belongs to the existing work/.
    pub(super) fn with_code_workspace(
        mut self,
        code: Option<super::task_worktree::Verified>,
    ) -> Result<Self> {
        if let Some(code) = code {
            if !code.cwd.starts_with(&self.work) || !code.bare.starts_with(&self.work) {
                return Err("Worktree en dehors du dossier de travail.".into());
            }
            self.cwd = code.cwd;
            self.workspace_git_dir = Some(code.bare);
        }
        Ok(self)
    }

    /// Keep a duplicate of the owner's locked open-file description. On Unix
    /// the actual engine gets a non-CLOEXEC duplicate, so loss of the wrapper
    /// cannot allow a concurrent wake while the engine is still running.
    pub(super) fn hold_lock(self, lock: &fs::File) -> Result<Self> {
        #[cfg(unix)]
        {
            let mut launch = self;
            launch.run_lock = Some(std::sync::Arc::new(lock.try_clone()?));
            Ok(launch)
        }
        #[cfg(not(unix))]
        {
            let _ = lock;
            Ok(self)
        }
    }

    #[cfg(all(unix, not(test)))]
    pub(super) fn helper_lock_fd(&self) -> Option<i32> {
        use std::os::fd::AsRawFd;
        self.run_lock.as_ref().map(|file| file.as_raw_fd())
    }

    pub(super) fn command(&self, engine: &str) -> Command {
        let mut cmd = Command::new(engine);
        cmd.current_dir(&self.cwd);
        #[cfg(unix)]
        if let Some(lock) = &self.run_lock {
            use std::os::{fd::AsRawFd, unix::process::CommandExt};
            let lock = std::sync::Arc::clone(lock);
            // SAFETY: fcntl is async-signal-safe; only the child descriptor's
            // close-on-exec flag changes, never the parent's. The lock remains
            // held until the last inherited descriptor is closed.
            unsafe {
                cmd.pre_exec(move || {
                    let fd = lock.as_raw_fd();
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    if flags == -1
                        || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        if let Some(home) = &self.home {
            cmd.env_clear();
            for key in ["PATH", "LANG", "LC_ALL", "LC_CTYPE", "TERM", "TZ"] {
                if let Some(value) = env::var_os(key) {
                    cmd.env(key, value);
                }
            }
            let (key, default) = engine_home(self.agent);
            cmd.env("HOME", home)
                .env(key, home.join(default))
                .env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_DATA_HOME", home.join(".local/share"))
                .env("XDG_STATE_HOME", home.join(".local/state"))
                .env("XDG_CACHE_HOME", home.join(".cache"));
        }
        #[cfg(target_os = "linux")]
        if let Some(ruleset) = &self.guard {
            cmd.env("TMPDIR", self.work.join("tmp"));
            ruleset.apply_on_exec(&mut cmd);
        }
        cmd
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::seccomp;
    use std::{
        fs::File,
        io,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::process::CommandExt,
        },
        path::{Path, PathBuf},
        process::Command,
        sync::Arc,
    };

    #[cfg(test)]
    mod tests;

    const VERSION: libc::c_uint = 1;
    const PATH_BENEATH: libc::c_int = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    // WRITE_FILE, REMOVE_* and MAKE_* are available starting with ABI 1.
    const ABI_1_WRITES: u64 = WRITE_FILE | ((REFER - 1) & !((1 << 4) - 1));

    #[repr(C, packed)]
    struct PathRule {
        access: u64,
        parent: libc::c_int,
    }

    pub(super) struct Ruleset {
        fd: Arc<File>,
        abi: libc::c_long,
        filter: Option<seccomp::Filter>,
    }

    impl Ruleset {
        pub(super) fn new(writable: &[PathBuf]) -> io::Result<Self> {
            // SAFETY: Linux ABI, no pointer is dereferenced in the version query.
            let version = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    std::ptr::null::<u8>(),
                    0usize,
                    VERSION,
                )
            };
            if version == -1 {
                return Err(io::Error::last_os_error());
            }
            if version < 1 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Aucune ABI Landlock disponible.",
                ));
            }
            Self::for_abi(writable, version)
        }

        fn for_abi(writable: &[PathBuf], abi: libc::c_long) -> io::Result<Self> {
            let access = ABI_1_WRITES
                | match abi {
                    1 => 0,
                    2 => REFER,
                    _ => REFER | TRUNCATE,
                };
            let filter = (abi < 3).then(seccomp::Filter::new).transpose()?;
            // SAFETY: handled_access_fs is the first u64 of the ruleset on all supported ABIs.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &access as *const u64,
                    size_of::<u64>(),
                    0u32,
                )
            };
            if fd == -1 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: successful create_ruleset returns a fresh owned, close-on-exec fd.
            let fd = Arc::new(unsafe { File::from_raw_fd(fd as libc::c_int) });
            let ruleset = Self { fd, abi, filter };
            for path in writable {
                ruleset.allow(path, access, libc::O_DIRECTORY)?;
            }
            ruleset.allow(Path::new("/dev/null"), access & (WRITE_FILE | TRUNCATE), 0)?;
            Ok(ruleset)
        }

        pub(super) fn report_mode(&self) {
            let mode = if self.filter.is_some() {
                "+ seccomp"
            } else {
                "(mode natif)"
            };
            eprintln!(
                "Protection des écritures : Landlock ABI {} {mode}.",
                self.abi
            );
        }

        fn allow(&self, path: &Path, access: u64, flags: libc::c_int) -> io::Result<()> {
            use std::os::unix::fs::OpenOptionsExt;
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | flags)
                .open(path)?;
            let rule = PathRule {
                access,
                parent: file.as_raw_fd(),
            };
            // SAFETY: valid descriptors and packed landlock_path_beneath_attr.
            if unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    self.fd.as_raw_fd(),
                    PATH_BENEATH,
                    &rule as *const PathRule,
                    0u32,
                )
            } == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub(super) fn apply_on_exec(&self, cmd: &mut Command) {
            let fd = Arc::clone(&self.fd);
            let filter = self.filter;
            // SAFETY: only async-signal-safe syscalls and errno reads in the child.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
                        || libc::syscall(libc::SYS_landlock_restrict_self, fd.as_raw_fd(), 0u32)
                            == -1
                    {
                        return Err(io::Error::last_os_error());
                    }
                    if let Some(filter) = filter {
                        filter.install()?;
                    }
                    Ok(())
                });
            }
        }
    }
}
