use super::{Agent, BotConfig, Profile};
use crate::store::Result;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) struct Launch {
    pub(super) work: PathBuf,
    home: Option<PathBuf>,
    agent: Agent,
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
            } else {
                writable.push(profile);
            }
            Some(linux::Ruleset::new(&writable).map_err(|e| {
                format!("Protection Landlock indisponible (ABI 3 requise sur Linux/WSL2) : {e}")
            })?)
        } else {
            None
        };
        Ok(Self {
            work,
            home,
            agent: config.agent,
            #[cfg(target_os = "linux")]
            guard,
        })
    }

    pub(super) fn command(&self, engine: &str) -> Command {
        let mut cmd = Command::new(engine);
        cmd.current_dir(&self.work);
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

    const VERSION: libc::c_uint = 1;
    const PATH_BENEATH: libc::c_int = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const TRUNCATE: u64 = 1 << 14;
    // WRITE_FILE and all directory mutation rights from Landlock ABI 3.
    const ALL_WRITES: u64 = WRITE_FILE | (((1 << 15) - 1) & !((1 << 4) - 1));

    #[repr(C, packed)]
    struct PathRule {
        access: u64,
        parent: libc::c_int,
    }

    pub(super) struct Ruleset(Arc<File>);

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
            if version < 3 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "ABI Landlock inférieure à 3",
                ));
            }
            // SAFETY: the ABI 3 ruleset starts with exactly one u64 handled_access_fs.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &ALL_WRITES as *const u64,
                    size_of::<u64>(),
                    0u32,
                )
            };
            if fd == -1 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: successful create_ruleset returns a fresh owned, close-on-exec fd.
            let ruleset = Self(Arc::new(unsafe { File::from_raw_fd(fd as libc::c_int) }));
            for path in writable {
                ruleset.allow(path, ALL_WRITES, libc::O_DIRECTORY)?;
            }
            ruleset.allow(Path::new("/dev/null"), WRITE_FILE | TRUNCATE, 0)?;
            Ok(ruleset)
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
                    self.0.as_raw_fd(),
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
            let fd = Arc::clone(&self.0);
            // SAFETY: only async-signal-safe syscalls and errno reads in the child.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == -1
                        || libc::syscall(libc::SYS_landlock_restrict_self, fd.as_raw_fd(), 0u32)
                            == -1
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
    }
}
