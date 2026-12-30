//! Owner-managed registry. The web and group surfaces use only registered IDs.
use super::{load_config, put_json, read_text, work_and_db};
use crate::{
    store::{self, Result},
    valid_bot_name,
};
use clap::{Args, Subcommand};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
};

const MAX_ROSTER_BYTES: usize = 512 * 1024;
const MAX_ENTRIES: usize = 512;
const MAX_RESULTS: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Presentation {
    #[serde(default)]
    pub(crate) folder: Option<String>,
    #[serde(default)]
    pub(crate) favorite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BotEntry {
    pub(crate) dir: PathBuf,
    #[serde(default)]
    pub(crate) folder: Option<String>,
    #[serde(default)]
    pub(crate) favorite: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Roster {
    version: u8,
    pub(crate) bots: BTreeMap<String, BotEntry>,
    #[serde(default)]
    pub(crate) groups: BTreeMap<String, Presentation>,
}

impl Default for Roster {
    fn default() -> Self {
        Self {
            version: 1,
            bots: BTreeMap::new(),
            groups: BTreeMap::new(),
        }
    }
}

/// Roster path is owner supplied, not a path from model/browser input.
/// Require an existing directory and an ordinary file name, canonicalize its
/// parent, and keep the lock next to the file (stable inode across renames).
pub(crate) fn roster_path(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or("Nom de fichier de registre invalide.")?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let absolute = std::path::absolute(parent)?;
    let canonical = parent.canonicalize()?;
    // Reject symbolic substitutions in any ancestor, not just at the file.
    for p in absolute.ancestors() {
        if !fs::symlink_metadata(p)?.is_dir() {
            return Err("Le dossier du registre doit être ordinaire, sans lien symbolique.".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::symlink_metadata(&canonical)?;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o022 != 0 {
            return Err("Le dossier parent du registre doit appartenir au propriétaire et ne pas être modifiable par d'autres utilisateurs.".into());
        }
    }
    Ok(canonical.join(name))
}

fn ordinary_private_file(path: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !metadata.is_file() {
        return Err("Le registre et son verrou doivent être des fichiers ordinaires.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Don't read or overwrite a registry that other Linux users can modify.
        if metadata.nlink() != 1
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err("Le registre et son verrou doivent appartenir au propriétaire, sans autre accès (0600).".into());
        }
    }
    Ok(true)
}

fn no_symlink_open(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    Ok(opts.open(path)?)
}

fn lock_path(path: &Path) -> Result<PathBuf> {
    let mut name = path.file_name().ok_or("Registre invalide.")?.to_owned();
    name.push(".lock");
    Ok(path.with_file_name(name))
}

fn lock(path: &Path) -> Result<File> {
    let path = lock_path(path)?;
    ordinary_private_file(&path)?;
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(&path)?;
    file.lock_exclusive()?;
    ordinary_private_file(&path)?;
    Ok(file)
}

fn valid_folder(folder: &str) -> bool {
    !folder.is_empty()
        && folder.len() <= 240
        && folder.split('/').count() <= 8
        && folder.split('/').all(|segment| {
            segment == segment.trim()
                && !segment.is_empty()
                && segment != "."
                && segment != ".."
                && segment.chars().count() <= 60
                && !segment.chars().any(|c| crate::unsafe_char(c) || c == '\\')
        })
}

fn validate_presentation(p: &Option<String>) -> Result<()> {
    if p.as_deref().is_some_and(|p| !valid_folder(p)) {
        return Err(
            "Dossier d'affichage invalide : segments non vides séparés par / (8 niveaux maximum)."
                .into(),
        );
    }
    Ok(())
}

fn inspect_bot_dir(dir: &Path, expect: Option<&str>) -> Result<(PathBuf, String)> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err("Dossier de bot ordinaire requis, les liens symboliques sont refusés.".into());
    }
    let canonical = dir.canonicalize()?;
    if !fs::symlink_metadata(canonical.join("bot.json"))?.is_file() {
        return Err("bot.json doit être un fichier ordinaire.".into());
    }
    let config = load_config(&canonical)?;
    if expect.is_some_and(|id| id != config.id) {
        return Err("L'identifiant du bot ne correspond plus au registre.".into());
    }
    Ok((canonical, config.id))
}

impl Roster {
    fn validate(&self, path: &Path) -> Result<()> {
        if self.version != 1 || self.bots.len() + self.groups.len() > MAX_ENTRIES {
            return Err("Version ou taille du registre non prise en charge.".into());
        }
        let mut group_name = path.file_name().ok_or("Registre invalide.")?.to_owned();
        group_name.push(".groups");
        let group_state = path.with_file_name(group_name);
        let mut dirs = BTreeSet::new();
        for (id, bot) in &self.bots {
            if !valid_bot_name(id)
                || !bot.dir.is_absolute()
                || dirs.iter().any(|other: &&PathBuf| {
                    bot.dir.starts_with(other) || other.starts_with(&bot.dir)
                })
                || !dirs.insert(&bot.dir)
            {
                return Err(
                    "Entrée de bot invalide, dupliquée ou imbriquée dans un autre bot.".into(),
                );
            }
            if path.starts_with(&bot.dir)
                || group_state.starts_with(&bot.dir)
                || bot.dir.starts_with(&group_state)
            {
                return Err("Le registre doit être hors des dossiers de tous les bots.".into());
            }
            validate_presentation(&bot.folder)?;
        }
        for (id, p) in &self.groups {
            if !valid_bot_name(id) {
                return Err("ID de groupe invalide.".into());
            }
            validate_presentation(&p.folder)?;
        }
        Ok(())
    }

    fn from_path(path: &Path, allow_missing: bool) -> Result<Self> {
        if !ordinary_private_file(path)? {
            return if allow_missing {
                Ok(Self::default())
            } else {
                Err("Registre inconnu : utilise bot roster add pour inscrire un bot.".into())
            };
        }
        let mut bytes = Vec::new();
        no_symlink_open(path)?
            .take((MAX_ROSTER_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_ROSTER_BYTES {
            return Err("Le registre dépasse 512 Kio.".into());
        }
        let roster: Self = serde_json::from_slice(&bytes)?;
        roster.validate(path)?;
        Ok(roster)
    }

    pub(crate) fn load(path: &Path) -> Result<Self> {
        // Atomic rename means readers see the complete old or new version.
        Self::from_path(&roster_path(path)?, false)
    }

    fn update(
        path: &Path,
        allow_missing: bool,
        update: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Self> {
        let path = roster_path(path)?;
        let _lock = lock(&path)?;
        let mut roster = Self::from_path(&path, allow_missing)?;
        update(&mut roster)?;
        roster.validate(&path)?;
        if serde_json::to_vec_pretty(&roster)?.len() + 1 > MAX_ROSTER_BYTES {
            return Err("Le registre dépasserait 512 Kio.".into());
        }
        put_json(&path, &roster)?;
        Ok(roster)
    }

    pub(crate) fn bot_dir(&self, id: &str) -> Result<PathBuf> {
        let entry = self.bots.get(id).ok_or("Bot non inscrit au registre.")?;
        let (canonical, _) = inspect_bot_dir(&entry.dir, Some(id))?;
        if canonical != entry.dir {
            return Err(
                "Le dossier du bot inscrit a changé : inscription propriétaire nécessaire.".into(),
            );
        }
        Ok(canonical)
    }

    #[allow(dead_code)] // called by group module
    pub(crate) fn register_group(path: &Path, id: &str) -> Result<()> {
        if !valid_bot_name(id) {
            return Err("ID de groupe invalide.".into());
        }
        Self::update(path, false, |r| {
            r.groups.entry(id.to_owned()).or_default();
            Ok(())
        })?;
        Ok(())
    }

    fn add(path: &Path, dir: &Path) -> Result<Self> {
        let (canonical, id) = inspect_bot_dir(dir, None)?;
        if roster_path(path)?.starts_with(&canonical) {
            return Err("Le registre doit être hors du dossier du bot.".into());
        }
        Self::update(path, true, |r| {
            if let Some(existing) = r.bots.get(&id) {
                if existing.dir != canonical {
                    return Err("Cet ID est déjà inscrit avec un autre dossier ; retire-le explicitement avant réinscription.".into());
                }
                return Ok(());
            }
            if r.bots.values().any(|b| b.dir == canonical) {
                return Err("Dossier déjà inscrit sous un autre ID.".into());
            }
            r.bots.insert(
                id,
                BotEntry {
                    dir: canonical,
                    folder: None,
                    favorite: false,
                },
            );
            Ok(())
        })
    }

    fn remove(path: &Path, id: &str) -> Result<Self> {
        Self::update(path, false, |r| {
            if r.bots.remove(id).is_none() {
                return Err("Bot non inscrit.".into());
            }
            Ok(())
        })
    }
}

/// Presentation properties never map to filesystem directories.
fn update_folder(
    path: &Path,
    bot: Option<&str>,
    group: Option<&str>,
    folder: Option<String>,
) -> Result<Roster> {
    validate_presentation(&folder)?;
    Roster::update(path, false, |r| {
        if let Some(id) = bot {
            r.bots.get_mut(id).ok_or("Bot non inscrit.")?.folder = folder;
        } else if let Some(id) = group {
            r.groups.get_mut(id).ok_or("Groupe non inscrit.")?.folder = folder;
        } else {
            return Err("Sélectionne un bot ou un groupe.".into());
        }
        Ok(())
    })
}

fn update_favorite(
    path: &Path,
    bot: Option<&str>,
    group: Option<&str>,
    value: bool,
) -> Result<Roster> {
    Roster::update(path, false, |r| {
        if let Some(id) = bot {
            r.bots.get_mut(id).ok_or("Bot non inscrit.")?.favorite = value;
        } else if let Some(id) = group {
            r.groups.get_mut(id).ok_or("Groupe non inscrit.")?.favorite = value;
        } else {
            return Err("Sélectionne un bot ou un groupe.".into());
        }
        Ok(())
    })
}

/// The web only selects a registered ID; the roster filename is server-owned.
pub(super) fn set_folder(file: &Path, kind: &str, id: &str, name: Option<&str>) -> Result<()> {
    let (bot, group) = match kind {
        "bot" => (Some(id), None),
        "group" => (None, Some(id)),
        _ => return Err("Type de présentation inconnu.".into()),
    };
    update_folder(file, bot, group, name.map(str::to_owned))?;
    Ok(())
}
pub(super) fn set_favorite(file: &Path, kind: &str, id: &str, value: bool) -> Result<()> {
    let (bot, group) = match kind {
        "bot" => (Some(id), None),
        "group" => (None, Some(id)),
        _ => return Err("Type de présentation inconnu.".into()),
    };
    update_favorite(file, bot, group, value)?;
    Ok(())
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(crate) enum SearchHit {
    Bot {
        bot: String,
        title: String,
    },
    Task {
        bot: String,
        item: i64,
        title: String,
        state: String,
    },
}

#[derive(Debug, Serialize)]
pub(crate) struct SearchWarning {
    pub(crate) bot: String,
    pub(crate) error: String,
}
#[derive(Debug, Serialize)]
pub(crate) struct SearchReport {
    pub(crate) hits: Vec<SearchHit>,
    pub(crate) warnings: Vec<SearchWarning>,
}

pub(crate) fn search(roster: &Roster, query: &str, db: Option<&Path>) -> Result<SearchReport> {
    let query = query.trim();
    if query.is_empty() || query.len() > 256 || query.chars().any(crate::unsafe_char) {
        return Err("Recherche vide ou invalide (256 octets maximum).".into());
    }
    let needle = query.to_lowercase();
    let number = query
        .strip_prefix('#')
        .unwrap_or(query)
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0);
    let mut report = SearchReport {
        hits: Vec::new(),
        warnings: Vec::new(),
    };
    for id in roster.bots.keys() {
        let result = (|| -> Result<()> {
            let dir = roster.bot_dir(id)?;
            let config = load_config(&dir)?;
            let soul_path = dir.join("SOUL.md");
            if !fs::symlink_metadata(&soul_path)?.is_file() {
                return Err("SOUL.md doit être un document ordinaire.".into());
            }
            let soul = read_text(&soul_path)?;
            if id.to_lowercase().contains(&needle) || soul.to_lowercase().contains(&needle) {
                report.hits.push(SearchHit::Bot {
                    bot: id.clone(),
                    title: id.clone(),
                });
            }
            if report.hits.len() == MAX_RESULTS {
                return Ok(());
            }
            let (_, path) = work_and_db(&dir, &config, db)?;
            for (item, title, state) in
                store::search_titles(&path, id, &needle, number, MAX_RESULTS - report.hits.len())?
            {
                report.hits.push(SearchHit::Task {
                    bot: id.clone(),
                    item,
                    title,
                    state,
                });
            }
            Ok(())
        })();
        if let Err(e) = result {
            report.warnings.push(SearchWarning {
                bot: id.clone(),
                error: crate::visible(&e.to_string()).chars().take(512).collect(),
            });
        }
        if report.hits.len() == MAX_RESULTS {
            break;
        }
    }
    Ok(report)
}

#[derive(Args)]
pub struct RosterArgs {
    /// Fichier JSON privé de registre, hors des dossiers des bots.
    #[arg(long)]
    file: PathBuf,
    /// JSON compact (JSON lisible par défaut).
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: RosterCommand,
}
#[derive(Subcommand)]
enum RosterCommand {
    /// Inscrire un bot existant, sans déplacer ni modifier ses fichiers.
    Add {
        #[arg(long)]
        dir: PathBuf,
    },
    /// Retirer l'inscription uniquement : les données et groupes restent intacts.
    Remove {
        #[arg(long)]
        bot: String,
    },
    /// Voir le registre persistant.
    List,
    /// Ranger un bot ou groupe dans un dossier de présentation.
    Folder {
        #[arg(long, required_unless_present = "group", conflicts_with = "group")]
        bot: Option<String>,
        #[arg(long, required_unless_present = "bot", conflicts_with = "bot")]
        group: Option<String>,
        #[arg(long, required_unless_present = "clear", conflicts_with = "clear")]
        name: Option<String>,
        #[arg(long)]
        clear: bool,
    },
    /// Épingler ou désépingler un bot ou groupe.
    Favorite {
        #[arg(long, required_unless_present = "group", conflicts_with = "group")]
        bot: Option<String>,
        #[arg(long, required_unless_present = "bot", conflicts_with = "bot")]
        group: Option<String>,
        #[arg(long, action = clap::ArgAction::Set, required = true)]
        value: bool,
    },
    /// Chercher par ID de bot, mission, titre de tâche ou numéro (#123).
    Search { query: String },
}

fn output<T: Serialize>(value: &T, compact: bool) -> Result<()> {
    if compact {
        println!("{}", serde_json::to_string(value)?);
    } else {
        println!("{}", serde_json::to_string_pretty(value)?);
    }
    Ok(())
}

pub(super) fn execute(args: RosterArgs, db: Option<&Path>) -> Result<()> {
    let RosterArgs {
        file,
        json,
        command,
    } = args;
    let r = match command {
        RosterCommand::Add { dir } => Roster::add(&file, &dir)?,
        RosterCommand::Remove { bot } => Roster::remove(&file, &bot)?,
        RosterCommand::List => Roster::load(&file)?,
        RosterCommand::Folder {
            bot,
            group,
            name,
            clear,
        } => {
            debug_assert_eq!(clear, name.is_none());
            let (kind, id) = if let Some(id) = &bot {
                ("bot", id)
            } else {
                ("group", group.as_ref().ok_or("Groupe absent.")?)
            };
            set_folder(&file, kind, id, name.as_deref())?;
            Roster::load(&file)?
        }
        RosterCommand::Favorite { bot, group, value } => {
            let (kind, id) = if let Some(id) = &bot {
                ("bot", id)
            } else {
                ("group", group.as_ref().ok_or("Groupe absent.")?)
            };
            set_favorite(&file, kind, id, value)?;
            Roster::load(&file)?
        }
        RosterCommand::Search { query } => {
            let report = search(&Roster::load(&file)?, &query, db)?;
            for warning in &report.warnings {
                eprintln!("Recherche partielle, {} : {}", warning.bot, warning.error);
            }
            return output(&report.hits, json);
        }
    };
    output(&r, json)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn presentation_for_registered_group_and_retry() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("roster.json");
        Roster::update(&file, true, |_| Ok(())).unwrap();
        assert!(set_favorite(&file, "group", "review", true).is_err());
        Roster::register_group(&file, "review").unwrap();
        set_folder(&file, "group", "review", Some("Travail/Revue")).unwrap();
        set_favorite(&file, "group", "review", true).unwrap();
        Roster::register_group(&file, "review").unwrap();
        let group = Roster::load(&file)
            .unwrap()
            .groups
            .remove("review")
            .unwrap();
        assert_eq!(group.folder.as_deref(), Some("Travail/Revue"));
        assert!(group.favorite);
    }
}
