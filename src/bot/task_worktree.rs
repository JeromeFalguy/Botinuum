//! Task-owned worktrees. Repositories are selected only from the owner's
//! explicit bot.json catalogue. We clone locally into the existing workspace
//! rather than letting an agent write the original repository's Git metadata.
use super::{
    BotConfig, chat, chat_queue, launch, load_config, put_json, read_json, run_lock, sync_dir,
    work_and_db,
};
use crate::store::{self, Result};
use clap::Subcommand;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

const ROOT: &str = "project-worktrees";
const PREFIX: &str = "task-wt-";
const MAX_DELEGATION: usize = 16 * 1024;
const MAX_PROMOTE: usize = 32;

#[derive(Subcommand)]
pub enum WorktreeCommand {
    /// Préparer ou retrouver le worktree isolé d’un item.
    Prepare {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        item: i64,
        #[arg(long)]
        repo: String,
        /// Confier le travail au fil ; un seul lancement initial par item.
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Ouvrir ou reprendre le terminal natif associé à cet item.
    Open {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        item: i64,
    },
    /// Retrouver les worktrees et leurs fils (y compris les items terminés).
    List {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Afficher le chemin et le fil d’un worktree d’item.
    Show {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        item: i64,
        #[arg(long)]
        json: bool,
    },
}

/// Metadata in work/ can be written by a bot. A thread stores a copy of this
/// association in its protected metadata before starting the first engine.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    item: i64,
    repository: String,
    source: PathBuf,
    db: PathBuf,
}

pub(super) struct Verified {
    pub(super) cwd: PathBuf,
    pub(super) bare: PathBuf,
    pub(super) item: i64,
    pub(super) db: PathBuf,
}

fn thread(item: i64) -> String {
    format!("{PREFIX}{item}")
}

pub(super) fn reserved_thread(name: &str) -> bool {
    name.starts_with(PREFIX)
}

fn check_id(item: i64) -> Result<()> {
    if item <= 0 {
        return Err("ID d’item invalide.".into());
    }
    Ok(())
}

pub(super) fn validate(repos: &BTreeMap<String, PathBuf>) -> Result<()> {
    if repos.len() > 64 {
        return Err("Maximum 64 dépôts de worktree par bot.".into());
    }
    for (name, path) in repos {
        if !crate::valid_bot_name(name) {
            return Err("Alias de dépôt invalide dans worktreeRepositories.".into());
        }
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err("Les dépôts de worktree doivent avoir un chemin absolu sans '..'.".into());
        }
    }
    Ok(())
}

fn workspace(dir: &Path, config: &BotConfig) -> Result<PathBuf> {
    if config.protect_control {
        launch::child_dir(dir, "work")
    } else {
        Ok(dir.to_owned())
    }
}

/// Check every component of an absolute path, instead of canonicalizing
/// through a link. The user must register a real local path.
fn ordinary_dir(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    if !path.is_absolute() {
        return Err("Chemin de dossier non absolu.".into());
    }
    for part in path.components() {
        if matches!(part, Component::ParentDir | Component::CurDir) {
            return Err("Composant de chemin interdit.".into());
        }
        current.push(part);
        // Windows Prefix alone (C:) is relative to that drive; inspect
        // only after RootDir has been appended.
        if matches!(part, Component::Prefix(_)) {
            continue;
        }
        if !fs::symlink_metadata(&current)?.is_dir() {
            return Err(format!("{} n’est pas un dossier ordinaire.", current.display()).into());
        }
    }
    Ok(())
}

fn source(dir: &Path, config: &BotConfig, repo: &str) -> Result<PathBuf> {
    let path = config
        .worktree_repositories
        .get(repo)
        .ok_or("Dépôt non autorisé par le propriétaire dans worktreeRepositories.")?;
    ordinary_dir(path)?;
    let canonical = path.canonicalize()?;
    // Refuse the bot's own tree or an ancestor of it as a source.
    if canonical.starts_with(dir) || dir.starts_with(&canonical) {
        return Err("Le dépôt source et le dossier du bot doivent être distincts.".into());
    }
    Ok(canonical)
}

fn ensure_dir(parent: &Path, name: &str) -> Result<PathBuf> {
    let path = parent.join(name);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&path) {
        Ok(()) => sync_dir(parent)?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    ordinary_dir(&path)?;
    Ok(path)
}

fn root(dir: &Path, config: &BotConfig) -> Result<PathBuf> {
    Ok(workspace(dir, config)?.join(ROOT))
}

fn binding_path(root: &Path, item: i64) -> PathBuf {
    root.join("items").join(format!("{item}.json"))
}

fn binding_record(root: &Path, item: i64) -> Result<Option<Binding>> {
    check_id(item)?;
    for directory in [root.to_owned(), root.join("items")] {
        match fs::symlink_metadata(&directory) {
            Ok(m) if m.is_dir() => ordinary_dir(&directory)?,
            Ok(_) => return Err("Le registre des worktrees n’est pas un dossier ordinaire.".into()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
    let path = binding_path(root, item);
    let value: Binding = match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => read_json(&path)?,
        Ok(_) => return Err("Le registre d’item doit être un fichier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if value.item != item || !crate::valid_bot_name(&value.repository) {
        return Err("Association worktree incohérente.".into());
    }
    Ok(Some(value))
}

pub(super) fn attached(dir: &Path, config: &BotConfig, item: i64) -> Result<bool> {
    Ok(binding_record(&root(dir, config)?, item)?.is_some())
}

fn paths(root: &Path, binding: &Binding) -> (PathBuf, PathBuf) {
    let repo = root.join("repositories").join(&binding.repository);
    (
        repo.join("bare.git"),
        repo.join("tasks").join(format!("item-{}", binding.item)),
    )
}

fn git_file(path: &Path) -> Result<String> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() {
        return Err("Le fichier de liaison Git doit être ordinaire.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.nlink() != 1 {
            return Err("Lien physique Git interdit.".into());
        }
    }
    super::read_text(path)
}

fn verify_common(bare: &Path, source: &Path) -> Result<()> {
    ordinary_dir(bare)?;
    for directory in ["objects", "refs", "objects/info"] {
        ordinary_dir(&bare.join(directory))?;
    }
    match fs::symlink_metadata(bare.join("worktrees")) {
        Ok(m) if m.is_dir() => ordinary_dir(&bare.join("worktrees"))?,
        Ok(_) => return Err("Registre Git de worktrees invalide.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    for path in ["objects/info/alternates", "objects/info/http-alternates"] {
        match fs::symlink_metadata(bare.join(path)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Ok(_) => return Err("Clone Git avec alternates interdit.".into()),
            Err(e) => return Err(e.into()),
        }
    }
    let marker = bare
        .parent()
        .ok_or("Clone Git sans parent.")?
        .join("source.json");
    let registered: PathBuf = serde_json::from_str(&git_file(&marker)?)?;
    if registered != source {
        return Err("Le marqueur du clone ne correspond plus au dépôt autorisé.".into());
    }
    for file in ["config", "HEAD"] {
        git_file(&bare.join(file))?;
    }
    Ok(())
}

/// A worktree MUST point at this bot's narrow, local clone. No arbitrary .git
/// indirection, symlink directory, or alternate repository can be used to
/// expand the native engine's writable roots.
fn verify(dir: &Path, config: &BotConfig, binding: &Binding) -> Result<Verified> {
    check_id(binding.item)?;
    if !crate::valid_bot_name(&binding.repository) {
        return Err("Alias de dépôt invalide.".into());
    }
    let configured = source(dir, config, &binding.repository)?;
    if binding.source != configured {
        return Err(
            "Le dépôt autorisé a changé ; association de worktree conservée, lancement refusé."
                .into(),
        );
    }
    let root = root(dir, config)?;
    let (bare, cwd) = paths(&root, binding);
    verify_common(&bare, &binding.source)?;
    ordinary_dir(&cwd)?;
    ordinary_dir(&bare.join("worktrees"))?;
    let meta = bare
        .join("worktrees")
        .join(format!("item-{}", binding.item));
    ordinary_dir(&meta)?;
    let expected_gitfile = meta.join("gitdir");
    let actual = git_file(&cwd.join(".git"))?;
    let actual = actual.trim_end_matches(['\r', '\n']);
    // Git uses an absolute path in the linked checkout and a reciprocal
    // gitdir file in the common repository. Never accept an arbitrary path.
    let prefix = actual
        .strip_prefix("gitdir: ")
        .ok_or("Liaison worktree Git invalide.")?;
    if Path::new(prefix) != meta {
        return Err("Le worktree ne pointe pas vers le clone Botinuum attendu.".into());
    }
    let reciprocal = git_file(&expected_gitfile)?;
    if Path::new(reciprocal.trim_end_matches(['\r', '\n'])) != cwd.join(".git") {
        return Err("Le clone Git ne pointe pas vers le worktree attendu.".into());
    }
    let common = git_file(&meta.join("commondir"))?;
    if common.trim_end_matches(['\r', '\n']) != "../.." {
        return Err("Le worktree utilise un Git dir commun inattendu.".into());
    }
    Ok(Verified {
        cwd,
        bare,
        item: binding.item,
        db: binding.db.clone(),
    })
}

pub(super) fn verify_thread(dir: &Path, config: &BotConfig, binding: &Binding) -> Result<Verified> {
    let current = binding_record(&root(dir, config)?, binding.item)?
        .ok_or("Association de worktree absente.")?;
    if current != *binding {
        return Err("L’association de worktree a changé depuis l’ouverture du fil.".into());
    }
    verify(dir, config, binding)
}

fn worktree_lock(root: &Path) -> Result<File> {
    let path = root.join(".lock");
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(&path)?;
    if !file.metadata()?.is_file() || !fs::symlink_metadata(&path)?.is_file() {
        return Err("Verrou de worktree invalide.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() != 1 {
            return Err("Lien physique interdit pour le verrou de worktree.".into());
        }
    }
    // A bot-controlled helper must not be able to hang the owner drainer
    // forever by keeping this cooperative workspace lock open.
    FileExt::try_lock_exclusive(&file).map_err(|e| format!("Worktree occupé ; réessaie : {e}"))?;
    Ok(file)
}

fn git(launch: Option<&launch::Launch>, work: &Path) -> Command {
    let mut cmd = launch.map_or_else(
        || {
            let mut cmd = Command::new("git");
            cmd.current_dir(work);
            cmd
        },
        |launch| launch.command("git"),
    );
    // Prevent ambient Git environment/config from selecting another repo,
    // a template, hooks, pager, SSH helper, or remote. The source path is
    // explicit and local; no fetch / push / shell interpretation.
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("-c")
        .arg(if cfg!(windows) {
            "core.hooksPath=NUL"
        } else {
            "core.hooksPath=/dev/null"
        })
        .arg("-c")
        .arg("protocol.allow=never")
        .arg("-c")
        .arg("protocol.file.allow=always")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("submodule.recurse=false")
        .arg("-c")
        .arg("gc.auto=0")
        .arg("-c")
        .arg("maintenance.auto=false")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn success(cmd: &mut Command, operation: &str) -> Result<()> {
    if !cmd.status()?.success() {
        return Err(
            format!("Git : {operation} a échoué. Les fichiers existants sont conservés.").into(),
        );
    }
    Ok(())
}

/// The bot can write its local clone's config during its work. Before a
/// management command checks out another tree, reject config that could make
/// Git invoke a filter, include arbitrary configuration, redirect worktree
/// paths, or execute a helper. Reading --file --no-includes only parses this
/// bounded ordinary config; no hooks/config programs are run.
fn verify_management_config(
    launch: Option<&launch::Launch>,
    work: &Path,
    bare: &Path,
) -> Result<()> {
    let output = git(launch, work)
        .args(["config", "--no-includes", "--file"])
        .arg(bare.join("config"))
        .args(["--name-only", "--list"])
        .stdout(Stdio::piped())
        .output()?;
    if !output.status.success() {
        return Err("Configuration Git locale illisible.".into());
    }
    let keys = String::from_utf8(output.stdout)?;
    for key in keys.lines() {
        let safe = matches!(
            key,
            "core.repositoryformatversion"
                | "core.filemode"
                | "core.bare"
                | "core.logallrefupdates"
                | "core.symlinks"
                | "core.ignorecase"
                | "core.precomposeunicode"
                | "user.name"
                | "user.email"
                | "extensions.objectformat"
        ) || key.starts_with("remote.")
            && (key.ends_with(".url") || key.ends_with(".fetch") || key.ends_with(".pushurl"));
        if !safe {
            return Err("Configuration Git locale non reconnue (filtre, hook ou autre extension potentielle) ; aucun checkout lancé.".into());
        }
    }
    Ok(())
}

fn prepare_inner(
    dir: &Path,
    config: &BotConfig,
    db: &Path,
    item: i64,
    repo: &str,
    launch: Option<&launch::Launch>,
) -> Result<Binding> {
    check_id(item)?;
    let db = check_db(dir, config, db)?;
    let item_row = store::get(&store::open_checked(&db)?, &config.id, item)?;
    if item_row.state != "todo"
        || item_row.transfer.is_some()
        || item_row.waiting.is_some()
        || item_row.incoming_pending()
    {
        return Err("Prépare un worktree pour un item ouvert.".into());
    }
    let source = source(dir, config, repo)?;
    let work = workspace(dir, config)?;
    let root = ensure_dir(&work, ROOT)?;
    let _lock = worktree_lock(&root)?;
    let items = ensure_dir(&root, "items")?;
    let binding = Binding {
        item,
        repository: repo.to_owned(),
        source,
        db,
    };
    if let Some(old) = binding_record(&root, item)? {
        if old != binding {
            return Err("Cet item a déjà un worktree associé à un autre dépôt.".into());
        }
    } else {
        put_json(&items.join(format!("{item}.json")), &binding)?;
    }
    let repository_dirs = ensure_dir(&root, "repositories")?;
    let repository = ensure_dir(&repository_dirs, repo)?;
    let tasks = ensure_dir(&repository, "tasks")?;
    let (bare, cwd) = paths(&root, &binding);
    // Keep an immutable (under normal use) source marker in the clone's
    // sibling directory so changing the alias cannot silently reuse the old
    // clone. All mutation remains scoped to the existing work/ sandbox.
    let marker = repository.join("source.json");
    match fs::symlink_metadata(&marker) {
        Ok(m) if m.is_file() => {
            if read_json::<PathBuf>(&marker)? != binding.source {
                return Err("Clone local déjà associé à un autre dépôt source.".into());
            }
        }
        Ok(_) => return Err("Marqueur de dépôt invalide.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            if bare.try_exists()? {
                return Err("Clone existant sans marqueur ; aucun remplacement.".into());
            }
            put_json(&marker, &binding.source)?;
        }
        Err(e) => return Err(e.into()),
    }
    match fs::symlink_metadata(&bare) {
        Ok(m) if m.is_dir() => ordinary_dir(&bare)?,
        Ok(_) => return Err("Le clone local doit être un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Clone (not hardlink/alternate) into a unique sibling first.
            // A failed clone never replaces an existing repository.
            let temp = tempfile::Builder::new()
                .prefix(".clone-")
                .tempdir_in(&repository)?;
            let target = temp.path().to_owned();
            success(
                git(launch, &work)
                    .args([
                        "clone",
                        "--bare",
                        "--no-local",
                        "--no-hardlinks",
                        "--no-recurse-submodules",
                        "--template=",
                        "--",
                    ])
                    .arg(&binding.source)
                    .arg(&target),
                "clone local",
            )?;
            ordinary_dir(&target)?;
            // Remove origin so a standard push will not target local source.
            // Bare clones may already omit the fetch mapping.
            success(
                git(launch, &work)
                    .arg("-C")
                    .arg(&target)
                    .args(["remote", "remove", "origin"]),
                "suppression de l’origine locale",
            )?;
            fs::rename(&target, &bare)?;
            sync_dir(&repository)?;
        }
        Err(e) => return Err(e.into()),
    }
    verify_common(&bare, &binding.source)?;
    match fs::symlink_metadata(&cwd) {
        Ok(m) if m.is_dir() => {
            verify(dir, config, &binding)?;
        }
        Ok(_) => return Err("Le chemin du worktree n’est pas un dossier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            verify_management_config(launch, &work, &bare)?;
            let branch = format!("botinuum/item-{item}");
            let status = git(launch, &work)
                .arg("-C")
                .arg(&bare)
                .args([
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ])
                .status()?;
            let mut add = git(launch, &work);
            add.arg("-C")
                .arg(&bare)
                .args(["worktree", "add", "--no-guess-remote"]);
            if status.success() {
                add.arg(&cwd).arg(&branch);
            } else if status.code() == Some(1) {
                add.args(["-b", &branch]).arg(&cwd).arg("HEAD");
            } else {
                return Err("Impossible de vérifier la branche du worktree.".into());
            }
            success(&mut add, "création du worktree")?;
            sync_dir(&tasks)?;
            verify(dir, config, &binding)?;
        }
        Err(e) => return Err(e.into()),
    }
    Ok(binding)
}

/// A delegated turn is staged in the writable workspace by the bot. Its ID is
/// deterministic for one item; only the owner-side drainer creates protected
/// metadata and the queue entry. No cross-bot or operator identity is involved.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Delegation {
    binding: Binding,
    db: PathBuf,
    prompt: String,
}
fn delegation_id(item: i64) -> Uuid {
    let digest = Sha256::digest(format!("botinuum worktree delegation v1:{item}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    Uuid::from_bytes(bytes)
}
fn delegation_path(root: &Path, item: i64) -> PathBuf {
    root.join("delegations").join(format!("{item}.json"))
}
fn delegation_record(root: &Path, item: i64) -> Result<Option<Delegation>> {
    let parent = root.join("delegations");
    match fs::symlink_metadata(&parent) {
        Ok(m) if m.is_dir() => ordinary_dir(&parent)?,
        Ok(_) => return Err("Registre de délégation invalide.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let file = delegation_path(root, item);
    let request: Delegation = match fs::symlink_metadata(&file) {
        Ok(m) if m.is_file() => read_json(&file)?,
        Ok(_) => return Err("La délégation doit être un fichier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if request.binding.item != item {
        return Err("ID de délégation incohérent.".into());
    }
    validate_prompt(&request.prompt)?;
    Ok(Some(request))
}
fn validate_prompt(prompt: &str) -> Result<()> {
    if prompt.trim().is_empty() || prompt.len() > MAX_DELEGATION {
        return Err(
            "Le message de délégation doit être non vide et ne pas dépasser 16 Kio.".into(),
        );
    }
    Ok(())
}
fn check_db(dir: &Path, config: &BotConfig, db: &Path) -> Result<PathBuf> {
    let (_, expected) = work_and_db(dir, config, Some(db))?;
    let parent = expected
        .parent()
        .ok_or("Base de todo sans dossier parent.")?;
    ordinary_dir(parent)?;
    for path in [
        expected.clone(),
        PathBuf::from(format!("{}-wal", expected.display())),
        PathBuf::from(format!("{}-shm", expected.display())),
        PathBuf::from(format!("{}-journal", expected.display())),
    ] {
        match fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    if m.nlink() != 1 {
                        return Err("Lien physique interdit pour la todo.".into());
                    }
                }
            }
            Ok(_) => return Err("Fichier de todo non ordinaire.".into()),
            Err(e) if e.kind() == ErrorKind::NotFound && path != expected => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(expected)
}
fn request_delegation(
    dir: &Path,
    config: &BotConfig,
    db: &Path,
    binding: &Binding,
    prompt: &str,
) -> Result<()> {
    validate_prompt(prompt)?;
    verify_thread(dir, config, binding)?;
    let root = root(dir, config)?;
    let db = check_db(dir, config, db)?;
    if db != binding.db {
        return Err("Base de todo différente de celle du worktree.".into());
    }
    let _lock = worktree_lock(&root)?;
    let request = Delegation {
        binding: binding.clone(),
        db,
        prompt: prompt.to_owned(),
    };
    let parent = ensure_dir(&root, "delegations")?;
    if let Some(old) = delegation_record(&root, binding.item)? {
        if old != request {
            return Err("Une délégation initiale existe déjà pour cet item ; utilise le fil de travail pour les nouveaux messages.".into());
        }
    } else {
        put_json(&parent.join(format!("{}.json", binding.item)), &request)?;
    }
    Ok(())
}

/// Called with run and queue locks held. A crash before enqueue leaves the
/// staged record; a crash afterward preserves the already committed queue ID.
/// Bound promotion per drain, never recursively promote requests created by
/// the delegated turns of that drain.
pub(super) fn promote(dir: &Path) -> Result<()> {
    let config = load_config(dir)?;
    let root = root(dir, &config)?;
    let parent = root.join("delegations");
    match fs::symlink_metadata(&parent) {
        Ok(m) if m.is_dir() => ordinary_dir(&parent)?,
        Ok(_) => return Err("Registre de délégation invalide.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let _control = super::automation::control_lock(dir)?;
    if super::automation::read_control(dir)?
        .bot
        .unwrap_or(config.paused)
    {
        return Ok(());
    }
    let _workspace = worktree_lock(&root)?;
    // Only list names of all retained requests. Bound actual admission
    // attempts (including malformed entries), rotating after the last item
    // so old rejected requests cannot starve the rest of the backlog.
    let cursor_path = dir.join(".worktree-delegation-cursor.json");
    let last: i64 = match fs::symlink_metadata(&cursor_path) {
        Ok(m) if m.is_file() => read_json(&cursor_path)?,
        Ok(_) => return Err("Curseur de délégation invalide.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        Err(e) => return Err(e.into()),
    };
    let mut items = Vec::new();
    for entry in fs::read_dir(&parent)? {
        let path = entry?.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(item) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|id| *id > 0)
        else {
            continue;
        };
        if path != delegation_path(&root, item) {
            continue;
        }
        items.push(item);
    }
    items.sort_unstable();
    let turn = items.partition_point(|id| *id <= last);
    items.rotate_left(turn);
    let mut count = 0;
    let mut cursor = last;
    for item in items {
        let id = delegation_id(item);
        // Existing queue ID is authoritative even when an agent mutates the
        // staging file or a prior attempt is failed/interrupted. Never replay.
        if chat_queue::record(dir, id)?.is_some() {
            continue;
        }
        if count >= MAX_PROMOTE {
            break;
        }
        count += 1;
        cursor = item;
        let result = (|| -> Result<()> {
            let request = delegation_record(&root, item)?.ok_or("Délégation absente.")?;
            verify_thread(dir, &config, &request.binding)?;
            let db = check_db(dir, &config, &request.db)?;
            if db != request.binding.db {
                return Err("Base de todo différente de celle du worktree.".into());
            }
            let connection = rusqlite::Connection::open_with_flags(
                &db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                    | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
            )?;
            let row = store::get(&connection, &config.id, item)?;
            if row.state != "todo"
                || row.transfer.is_some()
                || row.waiting.is_some()
                || row.incoming_pending()
            {
                return Err("L’item n’est plus ouvert.".into());
            }
            let name = thread(item);
            chat::ensure_worktree_thread_locked(dir, &name, &request.binding, false)?;
            let message = format!(
                "Travaille sur l’item #{} dans son worktree isolé. Consulte sa todo pour son contexte, puis traite la demande de délégation du bot :\n\n{}",
                item, request.prompt
            );
            chat_queue::enqueue_id(dir, &name, &message, Some(&db), id)?;
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!(
                "Délégation worktree item #{} non admise : {}",
                item,
                crate::visible(&e.to_string())
            );
        }
    }
    if cursor != last {
        put_json(&cursor_path, &cursor)?;
    }
    Ok(())
}

fn info(dir: &Path, config: &BotConfig, binding: &Binding) -> Value {
    let root = root(dir, config).unwrap_or_default();
    let (bare, path) = paths(&root, binding);
    let checked = verify(dir, config, binding);
    let delegation = delegation_record(&root, binding.item)
        .ok()
        .flatten()
        .map(|_| delegation_id(binding.item));
    json!({
        "item_id":binding.item,"repository":binding.repository,
        "source":binding.source,"worktree":path,"git_dir":bare,"db":binding.db,
        "initial_branch":format!("botinuum/item-{}",binding.item),
        "thread":thread(binding.item),"ready":checked.is_ok(),"delegation_id":delegation,
        "error":checked.err().map(|e|e.to_string())
    })
}

pub(super) fn schema() -> Value {
    json!({"item":{"type":"integer","minimum":1},"repo":{"type":"string","maxLength":60},"prompt":{"type":"string","maxLength":16384}})
}

pub(super) fn prepare_mcp(dir: &Path, db: &Path, bot: &str, args: &Value) -> Result<Value> {
    let dir = dir.canonicalize()?;
    let config = load_config(&dir)?;
    if config.id != bot {
        return Err("Identité du bot incohérente.".into());
    }
    let obj = args.as_object().ok_or("Arguments de worktree invalides.")?;
    if obj
        .keys()
        .any(|key| !["item", "repo", "prompt"].contains(&key.as_str()))
    {
        return Err("Argument inconnu : le dépôt source est défini par le propriétaire.".into());
    }
    let item = args["item"].as_i64().ok_or("ID d’item invalide.")?;
    let repo = args["repo"].as_str().ok_or("Alias de dépôt absent.")?;
    // MCP child already inherits the engine's protection. No owner-side
    // execution or wider writable roots: only the registered local source.
    let prompt = args
        .get("prompt")
        .map(|v| v.as_str().ok_or("Message de délégation invalide."))
        .transpose()?;
    if let Some(prompt) = prompt {
        validate_prompt(prompt)?;
    }
    let binding = prepare_inner(&dir, &config, db, item, repo, None)?;
    if let Some(prompt) = prompt {
        request_delegation(&dir, &config, db, &binding, prompt)?;
    }
    Ok(info(&dir, &config, &binding))
}

pub(super) fn execute(command: WorktreeCommand, db: Option<&Path>) -> Result<()> {
    match command {
        WorktreeCommand::Prepare {
            dir,
            item,
            repo,
            prompt,
            json: as_json,
        } => {
            let dir = dir.canonicalize()?;
            let lock = run_lock(&dir)?;
            let result = (|| -> Result<()> {
                let config = load_config(&dir)?;
                let (work, db) = work_and_db(&dir, &config, db)?;
                if let Some(prompt) = &prompt {
                    validate_prompt(prompt)?;
                }
                let launch =
                    launch::Launch::prepare(&dir, work, &config, false)?.hold_lock(&lock)?;
                let binding = prepare_inner(&dir, &config, &db, item, &repo, Some(&launch))?;
                if let Some(prompt) = &prompt {
                    request_delegation(&dir, &config, &db, &binding, prompt)?;
                }
                display(info(&dir, &config, &binding), as_json);
                Ok(())
            })();
            chat::drain_and_unlock(&dir, lock)?;
            result
        }
        WorktreeCommand::Open { dir, item } => {
            let dir = dir.canonicalize()?;
            let queue_lock = chat_queue::lock(&dir)?;
            let lock = run_lock(&dir)?;
            let config = load_config(&dir)?;
            let (_, database) = work_and_db(&dir, &config, db)?;
            store::get(&store::open_checked(&database)?, &config.id, item)?;
            let binding = binding_record(&root(&dir, &config)?, item)?
                .ok_or("Worktree absent ; utilise bot worktree prepare.")?;
            let selected = check_db(&dir, &config, &database)?;
            if selected != binding.db {
                return Err("Base de todo différente de celle du worktree.".into());
            }
            verify(&dir, &config, &binding)?;
            let name = thread(item);
            chat::ensure_worktree_thread_locked(&dir, &name, &binding, true)?;
            drop(queue_lock);
            let result = chat::open_locked(&dir, Some(&database), &name, &lock);
            chat::drain_and_unlock(&dir, lock)?;
            result
        }
        WorktreeCommand::Show {
            dir,
            item,
            json: as_json,
        } => {
            let dir = dir.canonicalize()?;
            let config = load_config(&dir)?;
            let binding =
                binding_record(&root(&dir, &config)?, item)?.ok_or("Worktree d’item inconnu.")?;
            display(info(&dir, &config, &binding), as_json);
            Ok(())
        }
        WorktreeCommand::List { dir, json: as_json } => {
            let dir = dir.canonicalize()?;
            let config = load_config(&dir)?;
            let root = root(&dir, &config)?;
            let records = root.join("items");
            let mut result = Vec::new();
            match fs::symlink_metadata(&records) {
                Ok(m) if m.is_dir() => {
                    ordinary_dir(&records)?;
                    for e in fs::read_dir(records)? {
                        let e = e?;
                        if !e.file_type()?.is_file() {
                            continue;
                        }
                        let path = e.path();
                        if path.extension().is_none_or(|x| x != "json") {
                            continue;
                        }
                        if let Some(item) = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .and_then(|s| s.parse::<i64>().ok())
                        {
                            if let Some(binding) = binding_record(&root, item)? {
                                result.push(info(&dir, &config, &binding));
                            }
                        }
                    }
                }
                Ok(_) => return Err("Registre worktree invalide.".into()),
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            result.sort_by_key(|v| v["item_id"].as_i64());
            if as_json {
                println!("{}", serde_json::to_string(&result)?);
            } else {
                for item in result {
                    display(item, false);
                }
            }
            Ok(())
        }
    }
}

fn display(value: Value, as_json: bool) {
    if as_json {
        println!("{value}");
    } else {
        println!(
            "Item {} : {} ({})",
            value["item_id"],
            value["worktree"].as_str().unwrap_or("?"),
            value["thread"].as_str().unwrap_or("?")
        );
        if value["ready"] != true {
            println!(
                "Indisponible : {}",
                crate::visible(value["error"].as_str().unwrap_or("?"))
            );
        }
    }
}
