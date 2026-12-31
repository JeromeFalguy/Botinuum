//! Operator-configured commands and a durable, independent result outbox.
//!
//! Only the operator config selects commands. They run through Launch with the
//! bot profile and write protection; never construct an executable or its
//! arguments from a model response or an event payload.
use crate::store::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const OUTPUT_LIMIT: usize = 8 * 1024;
const RESPONSE_LIMIT: usize = 32 * 1024;
// JSON can escape a byte as six bytes. Bound both the original data and the
// on-disk representation, but allow actual worst-case escaping.
const RECORD_LIMIT: u64 = 512 * 1024;
const HELPER_LIMIT: u64 = 3 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandRequest {
    command: String,
    args: Vec<String>,
    input: Option<Vec<u8>>,
    timeout_seconds: u64,
    inherited_lock_fd: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommandStatus {
    Succeeded,
    Failed,
    TimedOut,
    SpawnError,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct CommandReport {
    pub status: CommandStatus,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

pub(super) fn validate_command(command: &str, args: &[String], timeout_seconds: u64) -> Result<()> {
    if command.trim().is_empty()
        || command.len() > 4096
        || command.contains('\0')
        || args.len() > 64
        || args
            .iter()
            .any(|arg| arg.len() > 4096 || arg.contains('\0'))
        || args.iter().map(String::len).sum::<usize>() > 16 * 1024
    {
        return Err(
            "Commande ou arguments invalides (64 arguments, 16 Kio cumulés maximum).".into(),
        );
    }
    if !(1..=300).contains(&timeout_seconds) {
        return Err("Le délai de commande doit être compris entre 1 et 300 secondes.".into());
    }
    Ok(())
}

/// The supplied stdin is data only. The operator's configured executable and
/// literal arguments determine behavior; neither the OS shell nor interpolation
/// is implicit. On Unix we own a new process group and never wait for EOF from
/// arbitrary descendant processes. Non-Unix refuses execution rather than
/// silently dropping the time ceiling/descendant handling guarantees.
pub(super) fn execute_command(
    launch: &super::launch::Launch,
    command: &str,
    args: &[String],
    input: Option<&[u8]>,
    timeout_seconds: u64,
) -> Result<CommandReport> {
    validate_command(command, args, timeout_seconds)?;
    if input.is_some_and(|input| input.len() as u64 > RECORD_LIMIT) {
        return Err("Données de commande trop volumineuses.".into());
    }
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    {
        #[cfg(not(test))]
        return run_supervised(launch, command, args, input, timeout_seconds);
        // Unit tests exercise the very same worker directly. The compiled CLI
        // integration tests exercise the supervisor including wrapper death.
        #[cfg(test)]
        return unix::execute(launch.command(command), args, input, timeout_seconds);
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    )))]
    {
        let _ = launch;
        Err("Les commandes de pré-check et de livraison nécessitent Linux/WSL ou un Unix compatible.".into())
    }
}

#[cfg(all(
    not(test),
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    )
))]
fn run_supervised(
    launch: &super::launch::Launch,
    command: &str,
    args: &[String],
    input: Option<&[u8]>,
    timeout_seconds: u64,
) -> Result<CommandReport> {
    use std::{io::Write, os::unix::process::CommandExt, process::Stdio};
    let request = CommandRequest {
        command: command.to_owned(),
        args: args.to_owned(),
        input: input.map(<[u8]>::to_vec),
        timeout_seconds,
        inherited_lock_fd: launch.helper_lock_fd(),
    };
    let bytes = serde_json::to_vec(&request)?;
    if bytes.len() as u64 > HELPER_LIMIT {
        return Err("Demande de commande trop volumineuse.".into());
    }
    let exe = std::env::current_exe()?;
    let executable = exe
        .to_str()
        .ok_or("Chemin de l’exécutable Botinuum non UTF-8.")?;
    // The supervisor inherits the bot profile, Landlock and the run lock.
    // Its own process group is intentionally distinct from the wake wrapper
    // (including the outer relay worker's group). It independently enforces
    // the deadline and cleans up its command even after loss of the wrapper.
    let mut child = launch
        .command(executable)
        .arg("automation-command-helper")
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("Entrée de supervision absente.")?;
    let (result, written) = std::thread::scope(|scope| {
        let write = scope.spawn(move || stdin.write_all(&bytes));
        let result = child.wait_with_output();
        (result, write.join())
    });
    let result = result?;
    written.map_err(|_| "Écriture de supervision interrompue.")??;
    if !result.status.success() || result.stdout.len() as u64 > RECORD_LIMIT {
        return Err("La supervision de commande n’a pas rendu de rapport exploitable.".into());
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}

/// Hidden, same-account helper; not an authority boundary. The owner
/// launcher has already applied profile and Landlock before exec. The
/// bounded request comes only through stdin, never shell interpolation.
pub(super) fn supervise() -> Result<()> {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    {
        use std::io::{self, Write};
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take(HELPER_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > HELPER_LIMIT {
            return Err("Demande de commande trop volumineuse.".into());
        }
        let request: CommandRequest = serde_json::from_slice(&bytes)?;
        validate_command(&request.command, &request.args, request.timeout_seconds)?;
        if request
            .input
            .as_ref()
            .is_some_and(|input| input.len() as u64 > RECORD_LIMIT)
        {
            return Err("Données de commande trop volumineuses.".into());
        }
        if let Some(fd) = request.inherited_lock_fd {
            if fd < 3 {
                return Err("Descripteur de verrou de supervision invalide.".into());
            }
            // Keep the lock in the supervisor, never in the configured
            // executable. An escaped/detached descendant must not retain
            // the bot's lock after the supervised timeout.
            // SAFETY: fcntl operates on the inherited descriptor of this
            // process, and sets only its close-on-exec flag.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
        }
        // The helper inherits the work cwd/environment and write restrictions
        // from the protected launcher. Children inherit the same restrictions.
        let report = unix::execute(
            std::process::Command::new(request.command),
            &request.args,
            request.input.as_deref(),
            request.timeout_seconds,
        )?;
        let mut out = io::stdout().lock();
        serde_json::to_writer(&mut out, &report)?;
        out.write_all(b"\n")?;
        out.flush()?;
        Ok(())
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    )))]
    Err("Supervision de commande indisponible sur ce système.".into())
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd"
))]
mod unix {
    use super::{CommandReport, CommandStatus, OUTPUT_LIMIT, Result};
    use std::{
        io::{self, Read, Write},
        os::{fd::AsRawFd, unix::process::CommandExt},
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    fn nonblocking(stream: &impl AsRawFd) -> io::Result<()> {
        let fd = stream.as_raw_fd();
        // SAFETY: fd belongs to the stream throughout this function.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    struct Process {
        child: Child,
        cleanup: bool,
    }
    impl Process {
        /// Observe an exited group leader without reaping it. Until we kill
        /// the group and reap the child, its PID cannot be recycled into an
        /// unrelated process group (even if all our pipes have closed).
        fn has_exited(&self) -> io::Result<bool> {
            // SAFETY: waitid writes a siginfo_t and does not retain its address.
            // WNOWAIT explicitly leaves the child available for Child::wait.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            loop {
                let result = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.child.id() as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                };
                if result == 0 {
                    return Ok(unsafe { info.si_pid() } != 0);
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
        fn kill_group(&mut self) {
            // SAFETY: child is started in its own process group; a negative
            // process ID addresses that group, not the caller's process group.
            if let Ok(pid) = i32::try_from(self.child.id()) {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
    }
    impl Drop for Process {
        fn drop(&mut self) {
            if self.cleanup {
                self.kill_group();
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }
    }

    #[derive(Default)]
    struct Capture {
        bytes: Vec<u8>,
        truncated: bool,
        eof: bool,
    }
    impl Capture {
        fn drain(&mut self, stream: &mut impl Read) -> io::Result<()> {
            let mut buf = [0; 4096];
            // Bound one pass so a malicious continuous writer cannot starve the
            // timeout, the other stream, or the stdin writer.
            for _ in 0..16 {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        self.eof = true;
                        break;
                    }
                    Ok(n) => {
                        let keep = n.min(OUTPUT_LIMIT.saturating_sub(self.bytes.len()));
                        self.bytes.extend_from_slice(&buf[..keep]);
                        self.truncated |= keep < n;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        fn text(&mut self) -> String {
            let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
            if text.len() > OUTPUT_LIMIT {
                let mut end = OUTPUT_LIMIT;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                self.truncated = true;
            }
            text
        }
    }

    pub(super) fn execute(
        mut command: Command,
        args: &[String],
        input: Option<&[u8]>,
        timeout_seconds: u64,
    ) -> Result<CommandReport> {
        let deadline = Instant::now() + Duration::from_secs(timeout_seconds);
        let child = command
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(error) => {
                return Ok(CommandReport {
                    status: CommandStatus::SpawnError,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: error.to_string(),
                    stdout_truncated: false,
                    stderr_truncated: false,
                });
            }
        };
        let mut process = Process {
            child,
            cleanup: true,
        };
        let mut stdin = process.child.stdin.take();
        let mut stdout = process
            .child
            .stdout
            .take()
            .ok_or("Sortie de commande indisponible.")?;
        let mut stderr = process
            .child
            .stderr
            .take()
            .ok_or("Sortie d’erreur indisponible.")?;
        nonblocking(&stdout)?;
        nonblocking(&stderr)?;
        if let Some(stream) = &stdin {
            nonblocking(stream)?;
        }
        let mut output = Capture::default();
        let mut errors = Capture::default();
        let mut remaining = input.unwrap_or_default();
        let mut timed_out = false;
        let mut exited = false;

        loop {
            if !output.eof {
                output.drain(&mut stdout)?;
            }
            if !errors.eof {
                errors.drain(&mut stderr)?;
            }
            if let Some(stream) = &mut stdin {
                if !remaining.is_empty() {
                    match stream.write(remaining) {
                        Ok(n) => remaining = &remaining[n..],
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                || e.kind() == io::ErrorKind::Interrupted => {}
                        // A command may intentionally ignore stdin and report a
                        // nonzero code; never treat an incomplete input as a
                        // successful delivery below.
                        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                            stdin = None;
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                if remaining.is_empty() {
                    stdin = None;
                }
            }
            if !exited {
                exited = process.has_exited()?;
            }
            if exited && output.eof && errors.eof {
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                process.kill_group();
                if !exited {
                    let _ = process.child.kill();
                }
                // Best-effort final bounded capture. Escaped descendants must
                // never be able to hold our pipes open indefinitely.
                output.drain(&mut stdout)?;
                errors.drain(&mut stderr)?;
                break;
            }
            // Descendants holding output pipes are part of command execution.
            // If they finish normally before the deadline, their output is
            // captured; otherwise the group is killed at the deadline.
            thread::sleep(Duration::from_millis(5));
        }
        // No orphan background work even when a descendant closed the pipes.
        process.kill_group();
        if !exited {
            let _ = process.child.kill();
        }
        let exit = process.child.wait()?;
        process.cleanup = false;
        let status = if timed_out {
            CommandStatus::TimedOut
        } else if exit.success() && remaining.is_empty() {
            CommandStatus::Succeeded
        } else {
            CommandStatus::Failed
        };
        if !remaining.is_empty() && errors.bytes.len() < OUTPUT_LIMIT {
            let text =
                "\nBotinuum : la commande n’a pas consommé toutes les données d’entrée.".as_bytes();
            let keep = text.len().min(OUTPUT_LIMIT - errors.bytes.len());
            errors.bytes.extend_from_slice(&text[..keep]);
            errors.truncated |= keep < text.len();
        }
        Ok(CommandReport {
            status,
            exit_code: exit.code(),
            stdout: output.text(),
            stderr: errors.text(),
            stdout_truncated: output.truncated,
            stderr_truncated: errors.truncated,
        })
    }
}

fn default_timeout() -> u64 {
    30
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Destination {
    Thread {
        thread: String,
    },
    External {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(rename = "timeoutSeconds", default = "default_timeout")]
        timeout_seconds: u64,
    },
    Notification,
}

pub(super) fn validate_destination(dir: &Path, destination: &Destination) -> Result<()> {
    match destination {
        Destination::Thread { thread } => {
            super::chat::base_state_path(dir, thread, false)?;
            Ok(())
        }
        Destination::External {
            command,
            args,
            timeout_seconds,
        } => validate_command(command, args, *timeout_seconds),
        Destination::Notification => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Envelope {
    pub run_id: Uuid,
    pub bot_id: String,
    pub trigger: String,
    pub source_thread: String,
    pub completed_at_unix: u64,
    pub response: String,
}
impl Envelope {
    fn bounded(&self) -> Self {
        let mut result = self.clone();
        if result.response.len() > RESPONSE_LIMIT {
            const MARKER: &str = "\n[Réponse tronquée par Botinuum.]";
            let mut end = RESPONSE_LIMIT - MARKER.len();
            while !result.response.is_char_boundary(end) {
                end -= 1;
            }
            result.response.truncate(end);
            result.response.push_str(MARKER);
        }
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DeliveryStatus {
    Pending,
    Sending,
    Delivered,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct DeliveryReport {
    pub status: DeliveryStatus,
    pub attempts: u32,
    pub command: Option<CommandReport>,
    pub error: Option<String>,
    pub updated_at_unix: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeliveryRecord {
    pub envelope: Envelope,
    pub destination: Destination,
    pub report: DeliveryReport,
}

fn private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => super::sync_dir(path.parent().ok_or("Dossier parent de livraison absent.")?),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && fs::symlink_metadata(path)?.is_dir() => {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn root(dir: &Path) -> PathBuf {
    dir.join("deliveries")
}
fn record_path(dir: &Path, id: Uuid) -> PathBuf {
    root(dir).join(format!("{id}.json"))
}

fn recovery_path(dir: &Path, id: Uuid) -> Result<PathBuf> {
    Ok(super::launch::child_dir(dir, "runs")?.join(format!("{id}.delivery")))
}

fn pending_record(destination: &Destination, envelope: &Envelope) -> Result<DeliveryRecord> {
    Ok(DeliveryRecord {
        envelope: envelope.bounded(),
        destination: destination.clone(),
        report: DeliveryReport {
            status: DeliveryStatus::Pending,
            attempts: 0,
            command: None,
            error: None,
            updated_at_unix: super::unix_time()?,
        },
    })
}

pub(super) fn save_recovery(
    dir: &Path,
    destination: &Destination,
    envelope: &Envelope,
) -> Result<()> {
    super::put_json(
        &recovery_path(dir, envelope.run_id)?,
        &pending_record(destination, envelope)?,
    )
}

pub(super) fn clear_recovery(dir: &Path, id: Uuid) -> Result<()> {
    let path = recovery_path(dir, id)?;
    match fs::remove_file(&path) {
        Ok(()) => super::sync_dir(path.parent().ok_or("Journal parent absent.")?),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn read_recovery(dir: &Path, id: Uuid) -> Result<Option<DeliveryRecord>> {
    let path = recovery_path(dir, id)?;
    match fs::symlink_metadata(&path) {
        Ok(_) => {
            let record: DeliveryRecord = read_bounded(&path)?;
            if record.envelope.run_id != id {
                return Err("Identifiant de récupération incohérent.".into());
            }
            Ok(Some(record))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn read_bounded<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err("Un résultat doit être un fichier ordinaire.".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(RECORD_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > RECORD_LIMIT {
        return Err("Résultat trop volumineux.".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn read_record(dir: &Path, id: Uuid) -> Result<Option<DeliveryRecord>> {
    match fs::symlink_metadata(root(dir)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("deliveries/ doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    match fs::symlink_metadata(record_path(dir, id)) {
        Ok(m) if m.is_file() => {
            let record: DeliveryRecord = read_bounded(&record_path(dir, id))?;
            if record.envelope.run_id != id {
                return Err("Identifiant du résultat incohérent.".into());
            }
            Ok(Some(record))
        }
        Ok(_) => Err("Le résultat doit être un fichier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn read_report(dir: &Path, id: Uuid) -> Result<Option<DeliveryReport>> {
    Ok(read_record(dir, id)?.map(|record| record.report))
}

/// Call under the bot's run lock, before marking the model run succeeded.
/// No delivery side effect occurs here. A pending record survives a crash,
/// and a retry is independent of rerunning the model.
pub(super) fn prepare_delivery(
    dir: &Path,
    destination: &Destination,
    envelope: &Envelope,
) -> Result<()> {
    let record = pending_record(destination, envelope)?;
    private_dir(&root(dir))?;
    if let Some(existing) = read_record(dir, record.envelope.run_id)? {
        if existing.envelope != record.envelope || &existing.destination != destination {
            return Err("Une autre livraison existe déjà pour ce réveil.".into());
        }
        return Ok(());
    }
    super::put_json(&record_path(dir, record.envelope.run_id), &record)
}

fn write_inbox(dir: &Path, thread: Option<&str>, envelope: &Envelope) -> Result<()> {
    let inbox = match thread {
        Some(name) => {
            super::chat::base_state_path(dir, name, false)?;
            let threads = root(dir).join("threads");
            private_dir(&threads)?;
            threads.join(name)
        }
        None => root(dir).join("notifications"),
    };
    private_dir(&inbox)?;
    let path = inbox.join(format!("{}.json", envelope.run_id));
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => {
            let old: Envelope = read_bounded(&path)?;
            if old != *envelope {
                return Err(
                    "Le résultat de cette exécution existe avec un contenu différent.".into(),
                );
            }
            return Ok(());
        }
        Ok(_) => return Err("Le résultat doit être un fichier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    super::put_json(&path, envelope)
}

fn attempt(
    dir: &Path,
    launch: Option<&super::launch::Launch>,
    mut record: DeliveryRecord,
) -> Result<DeliveryReport> {
    let path = record_path(dir, record.envelope.run_id);
    record.report = DeliveryReport {
        status: DeliveryStatus::Sending,
        attempts: record
            .report
            .attempts
            .checked_add(1)
            .ok_or("Trop de tentatives de livraison.")?,
        command: None,
        error: None,
        updated_at_unix: super::unix_time()?,
    };
    // Persist the ambiguous state before any externally visible side effect.
    super::put_json(&path, &record)?;
    let outcome = match &record.destination {
        Destination::Thread { thread } => {
            write_inbox(dir, Some(thread), &record.envelope).map(|()| None)
        }
        Destination::Notification => write_inbox(dir, None, &record.envelope).map(|()| None),
        Destination::External {
            command,
            args,
            timeout_seconds,
        } => {
            let input = serde_json::to_vec(&record.envelope)?;
            launch
                .ok_or_else(|| "Lanceur du bot indisponible pour la livraison externe.".into())
                .and_then(|launch| {
                    execute_command(launch, command, args, Some(&input), *timeout_seconds)
                })
                .map(Some)
        }
    };
    match outcome {
        Ok(command) => {
            record.report.status = if command
                .as_ref()
                .is_none_or(|r| r.status == CommandStatus::Succeeded)
            {
                DeliveryStatus::Delivered
            } else {
                DeliveryStatus::Failed
            };
            record.report.command = command;
        }
        Err(error) => {
            record.report.status = DeliveryStatus::Failed;
            // Bound even path/OS error strings; command stdout/stderr have their
            // own separate limits and are never interpreted as instructions.
            record.report.error = Some(error.to_string().chars().take(2048).collect());
        }
    }
    record.report.updated_at_unix = super::unix_time()?;
    super::put_json(&path, &record)?;
    Ok(record.report)
}

/// Idempotent initial dispatch. Never implicitly repeat a failed or uncertain
/// external send. The caller holds the bot run lock throughout.
pub(super) fn deliver(
    dir: &Path,
    launch: Option<&super::launch::Launch>,
    destination: &Destination,
    envelope: &Envelope,
) -> Result<DeliveryReport> {
    prepare_delivery(dir, destination, envelope)?;
    let record = read_record(dir, envelope.run_id)?.ok_or("Résultat absent.")?;
    if record.report.status != DeliveryStatus::Pending {
        return Ok(record.report);
    }
    attempt(dir, launch, record)
}

/// Explicit owner operation (the caller holds the bot run lock). A stale
/// `sending` state is an unknown outcome, not proof the first send failed.
pub(super) fn retry_delivery(
    dir: &Path,
    launch: Option<&super::launch::Launch>,
    id: Uuid,
) -> Result<DeliveryReport> {
    let record = read_record(dir, id)?.ok_or("Résultat inconnu.")?;
    if record.report.status == DeliveryStatus::Delivered {
        return Err("Ce résultat a déjà été livré.".into());
    }
    attempt(dir, launch, record)
}

fn read_outbox(dir: &Path, records: &mut Vec<DeliveryRecord>) -> Result<()> {
    match fs::symlink_metadata(root(dir)) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("deliveries/ doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let mut error = None;
    for item in fs::read_dir(root(dir))? {
        let entry = (|| -> Result<Option<DeliveryRecord>> {
            let path = item?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                return Ok(None);
            }
            let id = Uuid::parse_str(
                path.file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or("Nom de résultat invalide.")?,
            )?;
            read_record(dir, id)
        })();
        match entry {
            Ok(Some(record)) => records.push(record),
            Ok(None) => {}
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    error.map_or(Ok(()), Err)
}

pub(super) fn list_deliveries(dir: &Path) -> Result<Vec<DeliveryRecord>> {
    let recoveries = fs::read_dir(super::launch::child_dir(dir, "runs")?)?
        .filter_map(|entry| match entry {
            Ok(entry) => entry
                .path()
                .extension()
                .filter(|ext| *ext == "delivery")
                .map(|_| Ok(entry.path())),
            Err(error) => Some(Err(error)),
        })
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut records = Vec::new();
    let mut error = read_outbox(dir, &mut records).err();
    let outbox_error = error.as_ref().map(ToString::to_string);
    for path in recoveries {
        let Some(id) = path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| Uuid::parse_str(name).ok())
        else {
            continue;
        };
        if records.iter().any(|r| r.envelope.run_id == id) {
            continue;
        }
        match read_recovery(dir, id) {
            Ok(Some(mut pending)) => {
                if let Some(error) = &outbox_error {
                    pending.report.status = DeliveryStatus::Failed;
                    pending.report.error = Some(error.clone());
                }
                records.push(pending);
            }
            Ok(None) => {}
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    if let Some(error) = error {
        if records.is_empty() {
            return Err(error);
        }
        eprintln!(
            "Livraisons partiellement disponibles : {}",
            crate::visible(&error.to_string())
        );
    }
    records.sort_by_key(|r| std::cmp::Reverse((r.envelope.completed_at_unix, r.envelope.run_id)));
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot() -> tempfile::TempDir {
        let temp = tempfile::tempdir().unwrap();
        super::super::init(
            &temp.path().join("bot"),
            "probe",
            super::super::Agent::Claude,
            super::super::Profile::Shared,
            false,
        )
        .unwrap();
        temp
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    fn execute_test(
        work: &Path,
        command: &str,
        args: &[String],
        input: Option<&[u8]>,
        timeout: u64,
    ) -> Result<CommandReport> {
        let mut cmd = std::process::Command::new(command);
        cmd.current_dir(work);
        unix::execute(cmd, args, input, timeout)
    }

    fn envelope() -> Envelope {
        Envelope {
            run_id: Uuid::new_v4(),
            bot_id: "probe".into(),
            trigger: "matin".into(),
            source_thread: "main".into(),
            completed_at_unix: 123,
            response: "résultat\navec \"guillemets\" et contrôle \u{1b}".into(),
        }
    }

    #[test]
    fn validates_command_bounds_and_destination() {
        assert!(validate_command("", &[], 2).is_err());
        assert!(validate_command("true", &["a\0b".into()], 2).is_err());
        assert!(validate_command("true", &[], 0).is_err());
        assert!(validate_command("true", &[], 301).is_err());
        assert!(validate_command("true", &vec!["a".into(); 65], 30).is_err());
        let temp = bot();
        let dir = temp.path().join("bot");
        assert!(
            validate_destination(
                &dir,
                &Destination::Thread {
                    thread: "../escape".into()
                }
            )
            .is_err()
        );
        assert!(
            validate_destination(
                &dir,
                &Destination::Thread {
                    thread: "missing".into()
                }
            )
            .is_err()
        );
        assert!(
            validate_destination(
                &dir,
                &Destination::Thread {
                    thread: "main".into()
                }
            )
            .is_ok()
        );
        let destination: Destination =
            serde_json::from_str(r#"{"type":"external","command":"cat","timeoutSeconds":12}"#)
                .unwrap();
        assert!(matches!(
            destination,
            Destination::External {
                timeout_seconds: 12,
                ..
            }
        ));
    }

    #[test]
    fn invalid_outbox_entry_does_not_hide_valid_and_recoverable_deliveries() {
        let temp = bot();
        let dir = temp.path().join("bot");
        let good = envelope();
        let recovery = envelope();
        prepare_delivery(&dir, &Destination::Notification, &good).unwrap();
        fs::write(record_path(&dir, Uuid::new_v4()), "invalid outbox entry").unwrap();
        assert_eq!(list_deliveries(&dir).unwrap()[0].envelope, good);
        save_recovery(&dir, &Destination::Notification, &recovery).unwrap();
        fs::write(
            recovery_path(&dir, Uuid::new_v4()).unwrap(),
            "invalid recovery",
        )
        .unwrap();

        let records = list_deliveries(&dir).unwrap();
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|r| r.envelope == good));
        assert!(
            records
                .iter()
                .any(|r| r.envelope == recovery && r.report.status == DeliveryStatus::Failed)
        );
    }

    #[test]
    fn local_deliveries_are_durable_bounded_and_idempotent() {
        let temp = bot();
        let dir = temp.path().join("bot");
        let mut envelope = envelope();
        envelope.response = "é".repeat(RESPONSE_LIMIT);
        let destination = Destination::Notification;
        prepare_delivery(&dir, &destination, &envelope).unwrap();
        assert!(!root(&dir).join("notifications").exists());
        let records = list_deliveries(&dir).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].report.status, DeliveryStatus::Pending);
        assert_eq!(records[0].report.attempts, 0);
        assert!(records[0].envelope.response.len() <= RESPONSE_LIMIT);
        assert!(
            records[0]
                .envelope
                .response
                .ends_with("[Réponse tronquée par Botinuum.]")
        );
        let result = deliver(&dir, None, &destination, &envelope).unwrap();
        assert_eq!(result.status, DeliveryStatus::Delivered);
        assert_eq!(result.attempts, 1);
        assert_eq!(
            deliver(&dir, None, &destination, &envelope).unwrap(),
            result
        );
        let path = root(&dir)
            .join("notifications")
            .join(format!("{}.json", envelope.run_id));
        assert_eq!(read_bounded::<Envelope>(&path).unwrap(), envelope.bounded());
        assert!(retry_delivery(&dir, None, envelope.run_id).is_err());
        assert!(
            prepare_delivery(
                &dir,
                &Destination::Thread {
                    thread: "main".into()
                },
                &envelope
            )
            .is_err()
        );
    }

    #[test]
    fn thread_delivery_does_not_create_new_turns() {
        let temp = bot();
        let dir = temp.path().join("bot");
        let envelope = envelope();
        let destination = Destination::Thread {
            thread: "main".into(),
        };
        let report = deliver(&dir, None, &destination, &envelope).unwrap();
        assert_eq!(report.status, DeliveryStatus::Delivered);
        let path = root(&dir)
            .join("threads/main")
            .join(format!("{}.json", envelope.run_id));
        assert_eq!(read_bounded::<Envelope>(&path).unwrap(), envelope);
        assert!(!dir.join("state.json").exists());
        assert_eq!(fs::read_dir(dir.join("runs")).unwrap().count(), 0);
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    #[test]
    fn command_captures_exit_and_passes_data_without_shell_expansion() {
        let temp = tempfile::tempdir().unwrap();
        let arg = "$(touch NOT_CREATED)".to_owned();
        let report =
            execute_test(temp.path(), "printf", &["%s".into(), arg.clone()], None, 2).unwrap();
        assert_eq!(report.status, CommandStatus::Succeeded);
        assert_eq!(report.stdout, arg);
        assert!(!temp.path().join("NOT_CREATED").exists());
        let report = execute_test(
            temp.path(),
            "sh",
            &["-c".into(), "printf bye >&2; exit 7".into()],
            None,
            1,
        )
        .unwrap();
        assert_eq!(report.status, CommandStatus::Failed);
        assert_eq!(report.exit_code, Some(7));
        assert_eq!(report.stderr, "bye");
        let report = execute_test(temp.path(), "/not/a/botinuum/executable", &[], None, 1).unwrap();
        assert_eq!(report.status, CommandStatus::SpawnError);
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    #[test]
    fn bounds_both_streams_even_under_continuous_output() {
        use std::time::{Duration, Instant};
        let temp = tempfile::tempdir().unwrap();
        let now = Instant::now();
        let report = execute_test(
            temp.path(),
            "sh",
            &["-c".into(), "yes stdout & yes stderr >&2 & wait".into()],
            None,
            1,
        )
        .unwrap();
        assert_eq!(report.status, CommandStatus::TimedOut);
        assert!(now.elapsed() < Duration::from_secs(3));
        assert_eq!(report.stdout.len(), OUTPUT_LIMIT);
        assert_eq!(report.stderr.len(), OUTPUT_LIMIT);
        assert!(report.stdout_truncated && report.stderr_truncated);
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    #[test]
    fn timeout_kills_background_child_that_retains_output() {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        let temp = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let report = execute_test(
            temp.path(),
            "sh",
            &["-c".into(), "(sleep 2; touch escaped) & exit 0".into()],
            None,
            1,
        )
        .unwrap();
        assert_eq!(report.status, CommandStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(1500));
        assert!(!temp.path().join("escaped").exists());
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd"
    ))]
    #[test]
    fn external_delivery_failure_explicit_retry_and_unknown_outcome() {
        let temp = bot();
        let dir = temp.path().join("bot");
        let config = super::super::load_config(&dir).unwrap();
        let lock = super::super::run_lock(&dir).unwrap();
        let launch = super::super::launch::Launch::prepare(&dir, dir.clone(), &config, false)
            .unwrap()
            .hold_lock(&lock)
            .unwrap();
        let envelope = envelope();
        let destination = Destination::External {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                "cat > received.json; printf x >> calls; test -e allow".into(),
            ],
            timeout_seconds: 2,
        };
        let failure = deliver(&dir, Some(&launch), &destination, &envelope).unwrap();
        assert_eq!(failure.status, DeliveryStatus::Failed);
        assert_eq!(failure.command.unwrap().exit_code, Some(1));
        assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "x");
        assert_eq!(
            read_bounded::<Envelope>(&dir.join("received.json")).unwrap(),
            envelope
        );
        // A normal redispatch must not repeat a known failed external call.
        assert_eq!(
            deliver(&dir, Some(&launch), &destination, &envelope)
                .unwrap()
                .status,
            DeliveryStatus::Failed
        );
        assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "x");
        // Recreate the state left behind by a crash after a bridge invocation.
        let mut record = read_record(&dir, envelope.run_id).unwrap().unwrap();
        record.report.status = DeliveryStatus::Sending;
        super::super::put_json(&record_path(&dir, envelope.run_id), &record).unwrap();
        assert_eq!(
            deliver(&dir, Some(&launch), &destination, &envelope)
                .unwrap()
                .status,
            DeliveryStatus::Sending
        );
        assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "x");
        fs::write(dir.join("allow"), "").unwrap();
        let retry = retry_delivery(&dir, Some(&launch), envelope.run_id).unwrap();
        assert_eq!(retry.status, DeliveryStatus::Delivered);
        assert_eq!(retry.attempts, 2);
        assert_eq!(fs::read_to_string(dir.join("calls")).unwrap(), "xx");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn command_and_external_bridge_obey_landlock() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("bot");
        super::super::init(
            &dir,
            "probe",
            super::super::Agent::Claude,
            super::super::Profile::Dedicated,
            true,
        )
        .unwrap();
        let config = super::super::load_config(&dir).unwrap();
        let lock = super::super::run_lock(&dir).unwrap();
        let work = dir.join("work");
        let launch = match super::super::launch::Launch::prepare(&dir, work.clone(), &config, false)
        {
            Ok(launch) => launch.hold_lock(&lock).unwrap(),
            Err(error)
                if error
                    .to_string()
                    .contains("Protection Landlock indisponible")
                    && std::env::var_os("BOTINUUM_REQUIRE_LANDLOCK").is_none() =>
            {
                assert!(!dir.join("blocked").exists());
                eprintln!("Landlock indisponible ici; lancement refusé avant la commande.");
                return;
            }
            Err(error) => panic!("Protection requise : {error}"),
        };
        let script = "if touch ../blocked; then exit 3; fi; printf permitted > allowed";
        let report =
            execute_command(&launch, "sh", &["-c".into(), script.into()], None, 2).unwrap();
        assert_eq!(report.status, CommandStatus::Succeeded);
        assert!(work.join("allowed").is_file());
        assert!(!dir.join("blocked").exists());
        let destination = Destination::External {
            command: "sh".into(),
            args: vec![
                "-c".into(),
                "cat > result.json; if touch ../blocked-bridge; then exit 3; fi".into(),
            ],
            timeout_seconds: 2,
        };
        let envelope = envelope();
        let result = deliver(&dir, Some(&launch), &destination, &envelope).unwrap();
        assert_eq!(result.status, DeliveryStatus::Delivered);
        assert_eq!(
            read_bounded::<Envelope>(&work.join("result.json")).unwrap(),
            envelope
        );
        assert!(!dir.join("blocked-bridge").exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_outbox_and_inbox() {
        use std::os::unix::fs::symlink;
        let temp = bot();
        let dir = temp.path().join("bot");
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, root(&dir)).unwrap();
        assert!(prepare_delivery(&dir, &Destination::Notification, &envelope()).is_err());
        fs::remove_file(root(&dir)).unwrap();
        fs::create_dir(root(&dir)).unwrap();
        symlink(&outside, root(&dir).join("notifications")).unwrap();
        let report = deliver(&dir, None, &Destination::Notification, &envelope()).unwrap();
        assert_eq!(report.status, DeliveryStatus::Failed);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }
}
