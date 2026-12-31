//! Owner-managed, append-only checkpoints of the bot's mutable MEMORY.md.
//! All operations run while holding the bot run lock. Checkpoints live in
//! the bot's control directory, outside Landlock's writable workspace.
use super::{INSTRUCTIONS_LIMIT, launch, load_config, run_lock, sync_dir, unix_time};
use crate::store::Result;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const HISTORY_DIR: &str = "memory-history";
// JSON escaping can enlarge an ASCII control character to six bytes.
const MAX_RECORD_BYTES: u64 = 6 * INSTRUCTIONS_LIMIT + 4096;
const MAX_VERSIONS: usize = 1000;

#[derive(Subcommand)]
pub enum MemoryCommand {
    /// Lister les versions observées de MEMORY.md, de la plus récente à la plus ancienne.
    List {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        /// Consulter les versions sauvegardées sans lire MEMORY.md (par ex. fichier endommagé).
        #[arg(long)]
        saved_only: bool,
    },
    /// Voir le contenu exact d'une version.
    Show {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
    },
    /// Comparer une version à la mémoire courante ou à une autre version.
    Diff {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        from: Uuid,
        #[arg(long)]
        to: Option<Uuid>,
    },
    /// Prévisualiser une restauration, puis la confirmer sur la même révision.
    Restore {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        id: Uuid,
        #[arg(long, requires = "expect")]
        apply: bool,
        #[arg(long, requires = "apply")]
        expect: Option<String>,
    },
    /// Prévisualiser la suppression des anciennes versions ; garder au moins la dernière.
    Prune {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=1000))]
        keep: u32,
        #[arg(long, requires = "expect")]
        apply: bool,
        #[arg(long, requires = "apply")]
        expect: Option<String>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    id: Uuid,
    sequence: u64,
    created_at_unix: u64,
    run_id: Option<Uuid>,
    reason: String,
    revision: String,
    content: Option<String>,
}

fn history_dir(dir: &Path) -> Result<Option<PathBuf>> {
    let path = dir.join(HISTORY_DIR);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_dir() && path.canonicalize()? == path => Ok(Some(path)),
        Ok(_) => Err("Le dossier d'historique mémoire doit être ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn ensure_history_dir(dir: &Path) -> Result<PathBuf> {
    if let Some(path) = history_dir(dir)? {
        return Ok(path);
    }
    let path = dir.join(HISTORY_DIR);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&path)?;
    sync_dir(dir)?;
    Ok(path)
}

fn open_regular(path: &Path) -> Result<File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(format!("{} doit être un fichier ordinaire.", path.display()).into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(format!("{} doit être un fichier ordinaire.", path.display()).into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(format!("{} ne doit pas être un lien physique.", path.display()).into());
        }
    }
    Ok(file)
}

fn read_limited(file: File, max: u64) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(format!("Fichier mémoire trop volumineux (limite : {max} octets).").into());
    }
    Ok(bytes)
}

/// Same limit as the launcher preamble. Absence and an empty file are distinct.
pub(super) fn read_memory(work: &Path) -> Result<Option<String>> {
    let path = work.join("MEMORY.md");
    match open_regular(&path) {
        Ok(file) => Ok(Some(String::from_utf8(read_limited(
            file,
            INSTRUCTIONS_LIMIT,
        )?)?)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            // A dangling link is already rejected as non-regular.
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A digest over presence and the exact UTF-8 bytes.
pub(super) fn revision(content: &Option<String>) -> String {
    let mut h = Sha256::new();
    if let Some(text) = content {
        h.update(b"present\0");
        h.update(text.as_bytes());
    } else {
        h.update(b"absent\0");
    }
    format!("{:x}", h.finalize())
}

/// Owner-side replacement; caller holds the lock and has recorded/reviewed
/// the current bytes. Never follows links and leaves no partial file.
pub(super) fn replace_memory(work: &Path, content: &Option<String>) -> Result<()> {
    let current = read_memory(work)?;
    if current == *content {
        return Ok(());
    }
    let path = work.join("MEMORY.md");
    if let Some(text) = content {
        if text.len() as u64 > INSTRUCTIONS_LIMIT {
            return Err("MEMORY.md dépasse 64 Kio.".into());
        }
        let mut f = NamedTempFile::new_in(work)?;
        f.write_all(text.as_bytes())?;
        f.as_file().sync_all()?;
        f.persist(&path)?;
    } else if current.is_some() {
        fs::remove_file(&path)?;
    }
    sync_dir(work)
}

fn record_name(record: &Snapshot) -> String {
    format!("{:020}-{}.json", record.sequence, record.id)
}

fn records(dir: &Path) -> Result<Vec<Snapshot>> {
    let Some(path) = history_dir(dir)? else {
        return Ok(vec![]);
    };
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Nom de version non UTF-8.")?;
        // A crash before publishing a NamedTempFile may leave a temporary file.
        if name.starts_with(".tmp") {
            continue;
        }
        if snapshots.len() == MAX_VERSIONS {
            return Err("L'historique mémoire dépasse sa limite de 1000 versions.".into());
        }
        let bytes = read_limited(open_regular(&entry.path())?, MAX_RECORD_BYTES)?;
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        if snapshot.sequence == 0
            || snapshot
                .content
                .as_ref()
                .is_some_and(|v| v.len() as u64 > INSTRUCTIONS_LIMIT)
            || snapshot.revision != revision(&snapshot.content)
            || record_name(&snapshot) != name
        {
            return Err("Version mémoire incohérente ; aucun changement effectué.".into());
        }
        snapshots.push(snapshot);
    }
    snapshots.sort_unstable_by_key(|r| r.sequence);
    if snapshots
        .windows(2)
        .any(|pair| pair[0].sequence == pair[1].sequence)
    {
        return Err("Séquence en double dans l'historique mémoire.".into());
    }
    Ok(snapshots)
}

fn append(
    dir: &Path,
    snapshots: &[Snapshot],
    content: Option<String>,
    run_id: Option<Uuid>,
    reason: &str,
) -> Result<()> {
    if snapshots.len() == MAX_VERSIONS {
        return Err("Historique mémoire plein (1000 versions). Prévisualise et confirme bot memory prune --keep N, puis réessaie.".into());
    }
    let sequence = snapshots.last().map_or(Ok(1), |r| {
        r.sequence.checked_add(1).ok_or("Séquence mémoire épuisée.")
    })?;
    let snapshot = Snapshot {
        id: Uuid::new_v4(),
        sequence,
        created_at_unix: unix_time()?,
        run_id,
        reason: reason.into(),
        revision: revision(&content),
        content,
    };
    let folder = ensure_history_dir(dir)?;
    let mut file = NamedTempFile::new_in(&folder)?;
    serde_json::to_writer(file.as_file_mut(), &snapshot)?;
    file.as_file().sync_all()?;
    file.persist_noclobber(folder.join(record_name(&snapshot)))?;
    sync_dir(&folder)
}

fn capture_inner(dir: &Path, work: &Path, run_id: Option<Uuid>, reason: &str) -> Result<()> {
    let content = read_memory(work)?;
    let snapshots = records(dir)?;
    if snapshots.last().is_none_or(|last| last.content != content) {
        append(dir, &snapshots, content, run_id, reason)?;
    }
    Ok(())
}

/// Observe the current complete version before/after native and headless
/// turns, after failures too. A killed wrapper's engine retains the existing
/// run lock; the next observation recovers its final on-disk bytes.
pub(super) fn capture(dir: &Path, work: &Path, run_id: Option<Uuid>, reason: &str) -> Result<()> {
    capture_inner(dir, work, run_id, reason)
}

/// Reserve capacity for a final version before a model or precheck can start.
pub(super) fn before_run(dir: &Path, work: &Path, run_id: Uuid) -> Result<()> {
    capture(dir, work, Some(run_id), "before-run")?;
    if records(dir)?.len() == MAX_VERSIONS {
        return Err(
            "Historique mémoire plein ; utilise bot memory prune avant un nouveau tour.".into(),
        );
    }
    Ok(())
}

fn version(snapshots: &[Snapshot], id: Uuid) -> Result<&Snapshot> {
    snapshots
        .iter()
        .find(|r| r.id == id)
        .ok_or_else(|| "Version mémoire inconnue.".into())
}
fn summary(r: &Snapshot) -> Value {
    json!({
        "id": r.id, "sequence": r.sequence, "created_at_unix": r.created_at_unix,
        "run_id": r.run_id, "reason": r.reason, "revision": r.revision,
        "present": r.content.is_some(), "bytes": r.content.as_ref().map_or(0, String::len),
    })
}

/// One bounded changed hunk (common prefix/suffix omitted). Exact before
/// and after byte strings accompany the hunk, including trailing newline
/// changes and the difference between absent and empty.
pub(super) fn diff(from: &Option<String>, to: &Option<String>) -> Value {
    let from_lines: Vec<&str> = from
        .as_deref()
        .unwrap_or("")
        .split_inclusive('\n')
        .collect();
    let to_lines: Vec<&str> = to.as_deref().unwrap_or("").split_inclusive('\n').collect();
    let prefix = from_lines
        .iter()
        .zip(&to_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = from_lines[prefix..]
        .iter()
        .rev()
        .zip(to_lines[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    json!({
        "changed": from != to, "from_present": from.is_some(), "to_present": to.is_some(),
        "from_revision": revision(from), "to_revision": revision(to),
        "line": prefix + 1,
        "removed": &from_lines[prefix..from_lines.len()-suffix],
        "added": &to_lines[prefix..to_lines.len()-suffix],
    })
}

/// JSON with otherwise invisible Unicode controls represented by escapes.
/// This is round-trippable; the terminal cannot reorder the displayed review.
pub(super) fn printable_json<T: Serialize>(value: &T) -> Result<String> {
    use std::fmt::Write as _;
    let raw = serde_json::to_string(value)?;
    let mut result = String::new();
    for c in raw.chars() {
        if crate::unsafe_char(c) {
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(result, "\\u{unit:04x}")?;
            }
        } else {
            result.push(c);
        }
    }
    Ok(result)
}

fn confirmation(kind: &str, dir: &Path, payload: &Value) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(kind.as_bytes());
    hash.update(b"\0");
    hash.update(dir.as_os_str().as_encoded_bytes());
    hash.update(b"\0");
    hash.update(serde_json::to_vec(payload)?);
    Ok(format!("{:x}", hash.finalize()))
}

fn execute_restore(
    dir: &Path,
    work: &Path,
    id: Uuid,
    apply: bool,
    expect: Option<String>,
) -> Result<()> {
    capture(dir, work, None, "observed")?;
    let snapshots = records(dir)?;
    let current = snapshots.last().ok_or("Aucune version mémoire.")?;
    let target = version(&snapshots, id)?;
    let payload = json!({"current": summary(current), "target": summary(target), "diff": diff(&current.content, &target.content)});
    let token = confirmation("restore", dir, &payload)?;
    if !apply {
        println!(
            "{}",
            printable_json(&json!({"preview": payload, "expect": token}))?
        );
        return Ok(());
    }
    if expect.as_deref() != Some(&token) {
        return Err("Aperçu de restauration périmé ; aucune restauration effectuée.".into());
    }
    if current.content != target.content {
        // Fail before replacing the current memory if its new checkpoint
        // could not be retained. The source version already exists durably.
        if snapshots.len() == MAX_VERSIONS {
            return Err(
                "Historique mémoire plein ; purge explicitement des versions avant de restaurer."
                    .into(),
            );
        }
        replace_memory(work, &target.content)?;
        capture(dir, work, None, "restore")?;
    }
    println!("{}", json!({"restored": id, "revision": target.revision}));
    Ok(())
}
fn execute_prune(dir: &Path, keep: usize, apply: bool, expect: Option<String>) -> Result<()> {
    let snapshots = records(dir)?;
    let remove = &snapshots[..snapshots.len().saturating_sub(keep)];
    let payload =
        json!({"keep": keep, "versions": snapshots.iter().map(summary).collect::<Vec<_>>()});
    let token = confirmation("prune", dir, &payload)?;
    if !apply {
        println!(
            "{}",
            printable_json(
                &json!({"keep": keep, "remove": remove.iter().map(summary).collect::<Vec<_>>(), "expect": token})
            )?
        );
        return Ok(());
    }
    if expect.as_deref() != Some(&token) {
        return Err("Aperçu de purge périmé ; aucune version supprimée.".into());
    }
    if let Some(folder) = history_dir(dir)? {
        for snapshot in remove {
            fs::remove_file(folder.join(record_name(snapshot)))?;
            sync_dir(&folder)?;
        }
    }
    println!(
        "{}",
        json!({"removed": remove.len(), "kept": snapshots.len() - remove.len()})
    );
    Ok(())
}

pub(super) fn execute(command: MemoryCommand) -> Result<()> {
    let dir = match &command {
        MemoryCommand::List { dir, .. }
        | MemoryCommand::Show { dir, .. }
        | MemoryCommand::Diff { dir, .. }
        | MemoryCommand::Restore { dir, .. }
        | MemoryCommand::Prune { dir, .. } => dir.canonicalize()?,
    };
    let _queue = super::chat_queue::lock(&dir)?;
    let _lock = run_lock(&dir)?;
    let config = load_config(&dir)?;
    let work = if config.protect_control {
        launch::child_dir(&dir, "work")?
    } else {
        dir.clone()
    };
    match command {
        MemoryCommand::List { saved_only, .. } => {
            if !saved_only {
                capture(&dir, &work, None, "observed")?;
            }
            println!(
                "{}",
                json!(records(&dir)?.iter().rev().map(summary).collect::<Vec<_>>())
            );
        }
        MemoryCommand::Show { id, .. } => {
            let snapshots = records(&dir)?;
            println!("{}", printable_json(version(&snapshots, id)?)?);
        }
        MemoryCommand::Diff { from, to, .. } => {
            let snapshots = records(&dir)?;
            let from = version(&snapshots, from)?;
            let target = match to {
                Some(id) => version(&snapshots, id)?.content.clone(),
                None => read_memory(&work)?,
            };
            println!("{}", printable_json(&diff(&from.content, &target))?);
        }
        MemoryCommand::Restore {
            id, apply, expect, ..
        } => execute_restore(&dir, &work, id, apply, expect)?,
        MemoryCommand::Prune {
            keep,
            apply,
            expect,
            ..
        } => execute_prune(&dir, keep as usize, apply, expect)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diff_distinguishes_absence_and_exact_newlines() {
        assert_ne!(revision(&None), revision(&Some(String::new())));
        let before = Some("a\nb\nc\n".into());
        let after = Some("a\nB\nc\n".into());
        assert_eq!(diff(&before, &after)["line"], 2);
        assert_eq!(diff(&before, &after)["removed"], json!(["b\n"]));
        assert_eq!(diff(&before, &after)["added"], json!(["B\n"]));
        assert_eq!(diff(&Some(String::new()), &None)["changed"], true);
        let value = json!("a\u{202e}b");
        let text = printable_json(&value).unwrap();
        assert!(!text.contains('\u{202e}'));
        assert!(text.contains("\\u202e"));
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), value);
    }
}
