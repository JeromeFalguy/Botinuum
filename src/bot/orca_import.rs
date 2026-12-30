//! Explicit, offline import from a prepared directory; never inspect a live Orca profile.
use super::{
    Agent, INSTRUCTIONS_LIMIT, Profile, SOUL, bot_tools, create_layout, ops, put_json, sync_dir,
};
use crate::{store::Result, valid_bot_name};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Format {
    #[default]
    Folder,
    OrcaSharingV1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
enum Part {
    Mission,
    Memory,
    Skills,
    Schedules,
}

#[derive(Args)]
pub struct ImportOrca {
    /// Dossier d’export préparé et relu, jamais le profil Orca actif.
    #[arg(long)]
    source: PathBuf,
    /// Nouveau dossier Botinuum (ne doit pas exister).
    #[arg(long)]
    dir: PathBuf,
    #[arg(long)]
    id: String,
    #[arg(long, value_enum, default_value_t = Format::Folder)]
    format: Format,
    #[arg(long, value_enum, default_value_t = Agent::Claude)]
    agent: Agent,
    #[arg(long, value_enum, default_value_t = Profile::Dedicated)]
    profile: Profile,
    #[arg(long, conflicts_with = "no_protect_control")]
    protect_control: bool,
    #[arg(long)]
    no_protect_control: bool,
    /// Éléments à reprendre (répéter ou séparer par virgules ; par défaut les quatre).
    #[arg(long, value_enum, value_delimiter = ',')]
    include: Vec<Part>,
    /// Limiter aux compétences nommées (répéter si nécessaire).
    #[arg(long)]
    skill: Vec<String>,
    /// Limiter aux identifiants de planning nommés (répéter si nécessaire).
    #[arg(long)]
    schedule: Vec<String>,
    /// Créer après relecture de l’aperçu ; sinon aucune écriture.
    #[arg(long, requires = "expect_revision")]
    apply: bool,
    /// Empreinte de l’aperçu, requise pour confirmer exactement les éléments sélectionnés.
    #[arg(long, requires = "apply")]
    expect_revision: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ScheduleInput {
    id: String,
    #[serde(default)]
    name: Option<String>,
    prompt: String,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    rrule: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    results: Option<String>,
}
#[derive(Deserialize)]
struct NativeManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    skills: Vec<NativeSkill>,
    memory: Vec<NativeMemory>,
    schedules: Vec<NativeSchedule>,
}
#[derive(Deserialize)]
struct NativeSkill {
    name: String,
}
#[derive(Deserialize)]
struct NativeMemory {
    topic: String,
}
#[derive(Deserialize)]
struct NativeSchedule {
    id: String,
    name: String,
    prompt: String,
    rrule: String,
    timezone: Option<String>,
    results: String,
}
impl From<NativeSchedule> for ScheduleInput {
    fn from(value: NativeSchedule) -> Self {
        Self {
            id: value.id,
            name: Some(value.name),
            prompt: value.prompt,
            cron: None,
            rrule: Some(value.rrule),
            timezone: value.timezone,
            results: Some(value.results),
        }
    }
}
#[derive(Debug, Serialize)]
struct SchedulePlan {
    source: ScheduleInput,
    /// Seules les règles validées entrent dans bot.json et toujours en pause.
    rule: Option<ops::Trigger>,
    manual_review: Option<String>,
}
#[derive(Serialize)]
struct Plan {
    source: PathBuf,
    destination: PathBuf,
    format: Format,
    id: String,
    agent: Agent,
    profile: Profile,
    protect_control: bool,
    include: BTreeSet<Part>,
    mission: Option<String>,
    memory: Option<String>,
    skills: BTreeMap<String, String>,
    schedules: BTreeMap<String, SchedulePlan>,
}

// Validate every existing component. The folder is an explicit, read-only
// owner export; all relative paths below are fixed or validated bare names.
fn directory(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let mut checked = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err("Chemin avec .. interdit pour un import.".into()),
            Component::CurDir => continue,
            _ => checked.push(component.as_os_str()),
        }
        if !fs::symlink_metadata(&checked)?.is_dir() {
            return Err(format!("Dossier ordinaire requis : {}.", checked.display()).into());
        }
    }
    Ok(checked.canonicalize()?)
}

fn destination(path: &Path) -> Result<PathBuf> {
    let path = std::path::absolute(path)?;
    let name = path.file_name().ok_or("Nom de destination invalide.")?;
    let parent = directory(
        path.parent()
            .ok_or("Dossier parent de destination absent.")?,
    )?;
    let path = parent.join(name);
    match fs::symlink_metadata(&path) {
        Ok(_) => Err("Le dossier de destination existe déjà ; aucun écrasement.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(path),
        Err(e) => Err(e.into()),
    }
}

// Use descriptor-relative opens on Unix so changes to a parent path between
// inspection and file opening cannot make us traverse a symlink.
#[cfg(unix)]
fn open_document_no_links(path: &Path) -> Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
        os::unix::ffi::OsStrExt,
    };
    let absolute = std::path::absolute(path)?;
    let mut components = absolute.components().peekable();
    if components.next() != Some(Component::RootDir) {
        return Err("Un chemin d’export absolu est requis.".into());
    }
    let mut current = File::open("/")?;
    while let Some(component) = components.next() {
        let Component::Normal(name) = component else {
            return Err("Composant de chemin d’export invalide.".into());
        };
        let name = CString::new(name.as_bytes())?;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if components.peek().is_some() {
                libc::O_DIRECTORY
            } else {
                0
            };
        // SAFETY: current is an owned open descriptor and name a valid C string;
        // on success openat returns a new descriptor owned by File below.
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        current = unsafe { File::from_raw_fd(fd) };
    }
    Ok(current)
}
#[cfg(not(unix))]
fn open_document_no_links(path: &Path) -> Result<File> {
    Ok(File::open(path)?)
}

fn read_document(path: &Path) -> Result<Option<String>> {
    read_document_with_limit(path, INSTRUCTIONS_LIMIT)
}

fn read_document_with_limit(path: &Path, limit: u64) -> Result<Option<String>> {
    // Reject linked directories as well as a linked final document. Open with
    // NOFOLLOW and NONBLOCK on Unix (FIFO must never hang an import).
    let parent = path.parent().ok_or("Chemin d’export invalide.")?;
    match fs::symlink_metadata(parent) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
        Ok(_) => {
            directory(parent)?;
        }
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Err(format!("Document ordinaire requis : {}.", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let file = open_document_no_links(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(format!(
            "Document ordinaire de {} Kio maximum requis : {}.",
            limit / 1024,
            path.display()
        )
        .into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(format!("Les liens physiques sont interdits : {}.", path.display()).into());
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || bytes.contains(&0) {
        return Err(format!(
            "Document d’export trop long ou binaire : {}.",
            path.display()
        )
        .into());
    }
    Ok(Some(String::from_utf8(bytes)?))
}

fn required_document(path: &Path) -> Result<String> {
    read_document(path)?
        .ok_or_else(|| format!("Document d’export absent : {}.", path.display()).into())
}

fn valid_names(names: impl IntoIterator<Item = String>) -> Result<BTreeSet<String>> {
    let mut selected = BTreeSet::new();
    let mut folded = BTreeSet::new();
    for name in names {
        if !valid_bot_name(&name) || !folded.insert(name.to_ascii_lowercase()) {
            return Err(
                "Nom d’export invalide ou dupliqué (lettres, chiffres, tirets, underscores)."
                    .into(),
            );
        }
        selected.insert(name);
        if selected.len() > 64 {
            return Err("Au plus 64 éléments de chaque catégorie peuvent être importés.".into());
        }
    }
    Ok(selected)
}

fn skill_names(root: &Path) -> Result<BTreeSet<String>> {
    let path = root.join("skills");
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(e.into()),
        Ok(_) => {
            directory(&path)?;
        }
    }
    let mut names = Vec::new();
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            return Err("Lien symbolique interdit dans skills/.".into());
        }
        if entry.file_type()?.is_dir() {
            names.push(
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "Nom de compétence non UTF-8.")?,
            );
        }
    }
    valid_names(names)
}

fn restrict(available: BTreeSet<String>, selected: &[String]) -> Result<BTreeSet<String>> {
    if selected.is_empty() {
        return Ok(available);
    }
    let requested = valid_names(selected.iter().cloned())?;
    if !requested.is_subset(&available) {
        return Err("Un élément sélectionné est absent de l’export.".into());
    }
    Ok(requested)
}

fn read_skills(root: &Path, names: BTreeSet<String>) -> Result<BTreeMap<String, String>> {
    let mut skills = BTreeMap::new();
    let mut bytes = 0u64;
    for name in names {
        let path = root.join("skills").join(&name).join("SKILL.md");
        let content = required_document(&path)?;
        if content.trim().is_empty() {
            return Err(format!("Compétence vide : {name}.").into());
        }
        bytes += content.len() as u64;
        if bytes > INSTRUCTIONS_LIMIT {
            return Err("Les compétences sélectionnées dépassent 64 Kio.".into());
        }
        // Import only the instruction document, never scripts, hooks, tool configs,
        // hidden files, or linked agent-specific skill copies.
        skills.insert(name, content);
    }
    Ok(skills)
}

fn read_native_memory(root: &Path, topics: Vec<String>) -> Result<Option<String>> {
    let mut combined = String::new();
    for name in valid_names(topics)? {
        let path = root.join("memory").join(format!("{name}.md"));
        let content = required_document(&path)?;
        combined.push_str(&format!("## {name}\n\n{content}\n\n"));
        if combined.len() as u64 > INSTRUCTIONS_LIMIT {
            return Err("Les notes de mémoire sélectionnées dépassent 64 Kio.".into());
        }
    }
    Ok((!combined.is_empty()).then_some(combined))
}

/// Conservative equivalent for the explicit Orca RRULE subset. UTC and
/// all clock components must be stated: no local-time or DTSTART guesses.
fn rrule_to_cron(rrule: &str) -> Option<String> {
    let rrule = rrule.strip_prefix("RRULE:").unwrap_or(rrule);
    let mut fields = BTreeMap::new();
    for field in rrule.split(';') {
        let (key, value) = field.split_once('=')?;
        if value.is_empty() || fields.insert(key, value).is_some() {
            return None;
        }
    }
    let freq = fields.remove("FREQ")?;
    let minute = fields.remove("BYMINUTE")?;
    let simple_num = |s: &str, max: u8| {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && s.parse::<u8>().is_ok_and(|n| n <= max)
    };
    if !simple_num(minute, 59) {
        return None;
    }
    let cron = match freq {
        "HOURLY" => format!("{minute} * * * *"),
        "DAILY" | "WEEKLY" => {
            let hour = fields.remove("BYHOUR")?;
            if !simple_num(hour, 23) {
                return None;
            }
            let days = if freq == "WEEKLY" {
                let mut selected = BTreeSet::new();
                for day in fields.remove("BYDAY")?.split(',') {
                    let day = match day {
                        "SU" => "0",
                        "MO" => "1",
                        "TU" => "2",
                        "WE" => "3",
                        "TH" => "4",
                        "FR" => "5",
                        "SA" => "6",
                        _ => return None,
                    };
                    if !selected.insert(day) {
                        return None;
                    }
                }
                selected.into_iter().collect::<Vec<_>>().join(",")
            } else {
                "*".to_owned()
            };
            format!("{minute} {hour} * * {days}")
        }
        _ => return None,
    };
    fields.is_empty().then_some(cron)
}

fn schedule_plan(source: ScheduleInput) -> SchedulePlan {
    let attempt = || -> Result<ops::Trigger> {
        if source.id == super::memory_maintenance::TRIGGER {
            return Err(
                "Nom réservé à la routine mémoire Botinuum ; renommer manuellement.".into(),
            );
        }
        if source.timezone.as_deref() != Some("UTC") {
            return Err(
                "Fuseau non UTC ou non précisé : conversion manuelle requise (heure d’été).".into(),
            );
        }
        if source.results.as_deref().is_some_and(|r| r != "chat") {
            return Err(
                "Destination de résultat externe : reconfiguration manuelle requise.".into(),
            );
        }
        let cron = match (&source.cron, &source.rrule) {
            (Some(cron), None) => cron.clone(),
            (None, Some(rrule)) => rrule_to_cron(rrule).ok_or(
                "RRULE non équivalente à un cron UTC pris en charge ; revoir manuellement.",
            )?,
            _ => return Err("Une seule expression de planning cron ou RRULE est requise.".into()),
        };
        let rule: ops::Trigger = serde_json::from_value(json!({
            "type": "schedule", "prompt": source.prompt, "paused": true,
            "schedule": {"cron": cron, "timezone": "UTC"}, "thread": {"type": "main"}
        }))?;
        ops::validate_trigger_shape(&source.id, &rule)?;
        Ok(rule)
    };
    let (rule, manual_review) = match attempt() {
        Ok(rule) => (Some(rule), None),
        Err(e) => (None, Some(e.to_string())),
    };
    SchedulePlan {
        source,
        rule,
        manual_review,
    }
}

fn schedules(
    root: &Path,
    native: Option<NativeManifest>,
    selected: &[String],
) -> Result<BTreeMap<String, SchedulePlan>> {
    let rows: Vec<ScheduleInput> = match native {
        Some(manifest) => manifest.schedules.into_iter().map(Into::into).collect(),
        None => match read_document(&root.join("schedules.json"))? {
            Some(text) => serde_json::from_str(&text)?,
            None => Vec::new(),
        },
    };
    let names = valid_names(rows.iter().map(|row| row.id.clone()))?;
    let names = restrict(names, selected)?;
    Ok(rows
        .into_iter()
        .filter(|row| names.contains(&row.id))
        .map(|row| (row.id.clone(), schedule_plan(row)))
        .collect())
}

fn plan(args: &ImportOrca) -> Result<Plan> {
    if !valid_bot_name(&args.id) {
        return Err("ID de bot invalide.".into());
    }
    let source = directory(&args.source)?;
    let destination = destination(&args.dir)?;
    if destination.starts_with(&source) {
        return Err("La destination doit être située hors du dossier d’export.".into());
    }
    let include: BTreeSet<_> = if args.include.is_empty() {
        [Part::Mission, Part::Memory, Part::Skills, Part::Schedules]
            .into_iter()
            .collect()
    } else {
        args.include.iter().copied().collect()
    };
    if !args.skill.is_empty() && !include.contains(&Part::Skills)
        || !args.schedule.is_empty() && !include.contains(&Part::Schedules)
    {
        return Err("La catégorie des éléments sélectionnés est exclue.".into());
    }
    let mut native = if args.format == Format::OrcaSharingV1 {
        // Canonical upstream workspace/archive path at the pinned Orca commit.
        // A flat bot.json is not the native package; reject ambiguity rather
        // than selecting a different manifest from the one the owner expects.
        match fs::symlink_metadata(source.join("bot.json")) {
            Ok(_) => return Err("bot.json à la racine : format Orca V1 ambigu ou non canonique ; attends dev.orca.bot-sharing/bot.json.".into()),
            Err(e) if e.kind()==ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let manifest_path = source.join("dev.orca.bot-sharing/bot.json");
        let manifest: NativeManifest = serde_json::from_str(
            &read_document_with_limit(&manifest_path, 256 * 1024)?
                .ok_or("Manifest Orca V1 absent : dev.orca.bot-sharing/bot.json.")?,
        )?;
        if manifest.schema_version != 1 {
            return Err("Schéma du partage Orca non pris en charge (seul V1 est admis).".into());
        }
        Some(manifest)
    } else {
        None
    };
    let mission = if include.contains(&Part::Mission) {
        let text = read_document(&source.join("SOUL.md"))?;
        if args.format == Format::OrcaSharingV1 && text.is_none() {
            return Err("SOUL.md absent du partage Orca V1 sélectionné.".into());
        }
        if text.as_ref().is_some_and(|text| text.trim().is_empty()) {
            return Err("La mission de l’export est vide.".into());
        }
        text
    } else {
        None
    };
    let memory = if include.contains(&Part::Memory) {
        match &mut native {
            Some(manifest) => read_native_memory(
                &source,
                std::mem::take(&mut manifest.memory)
                    .into_iter()
                    .map(|m| m.topic)
                    .collect(),
            )?,
            None => read_document(&source.join("MEMORY.md"))?,
        }
    } else {
        None
    };
    let skills = if include.contains(&Part::Skills) {
        let names = match &mut native {
            Some(manifest) => valid_names(
                std::mem::take(&mut manifest.skills)
                    .into_iter()
                    .map(|s| s.name),
            )?,
            None => skill_names(&source)?,
        };
        read_skills(&source, restrict(names, &args.skill)?)?
    } else {
        BTreeMap::new()
    };
    let schedules = if include.contains(&Part::Schedules) {
        schedules(&source, native, &args.schedule)?
    } else {
        BTreeMap::new()
    };
    if mission.is_none() && memory.is_none() && skills.is_empty() && schedules.is_empty() {
        return Err("Aucun élément sélectionné trouvé dans le dossier d’export.".into());
    }
    Ok(Plan {
        source,
        destination,
        format: args.format,
        id: args.id.clone(),
        agent: args.agent,
        profile: args.profile,
        protect_control: args.protect_control
            || (args.profile == Profile::Dedicated && !args.no_protect_control),
        include,
        mission,
        memory,
        skills,
        schedules,
    })
}

fn revision(plan: &Plan) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&("botinuum-orca-import-v1", plan))?)
    ))
}

fn sync_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        } else if entry.file_type()?.is_file() {
            File::open(entry.path())?.sync_all()?;
        } else {
            return Err("Fichier d’étape d’import inattendu.".into());
        }
    }
    sync_dir(path)
}

// On Linux/WSL renameat2 provides atomic no-replace semantics for directories.
// A plain Unix rename would overwrite an existing empty directory (race), so
// never fall back to it. Windows rename fails for an existing directory.
fn publish(from: &Path, to: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let from = CString::new(from.as_os_str().as_bytes())?;
        let to = CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: NUL-terminated paths are valid for the duration of this call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    #[cfg(windows)]
    fs::rename(from, to)?;
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (from, to);
        return Err(
            "Publication atomique sans écrasement prise en charge sous Linux/WSL et Windows."
                .into(),
        );
    }
    Ok(())
}

pub(super) fn execute(args: ImportOrca) -> Result<()> {
    let plan = plan(&args)?;
    let revision = revision(&plan)?;
    if !args.apply {
        println!(
            "{}",
            super::memory_history::printable_json(
                &json!({"revision": revision, "plan": plan, "note": "Relire tous les textes, retirer les secrets et confirmer explicitement. Les règles importées sont en pause ; les autres restent à revoir. Les configurations, identifiants, scripts, transcripts et outils ne sont pas copiés."})
            )?
        );
        return Ok(());
    }
    if args.expect_revision.as_deref() != Some(&revision) {
        return Err(
            "L’export, la destination ou la sélection a changé ; relire un nouvel aperçu.".into(),
        );
    }
    let parent = plan.destination.parent().ok_or("Dossier parent absent.")?;
    let stage = tempfile::Builder::new()
        .prefix(".botinuum-import-")
        .tempdir_in(parent)?;
    let bot = stage.path().join("bot");
    create_layout(
        &bot,
        &plan.id,
        plan.agent,
        plan.profile,
        plan.protect_control,
        plan.mission.as_deref().unwrap_or(SOUL),
    )?;
    if let Some(memory) = &plan.memory {
        let work = if plan.protect_control {
            bot.join("work")
        } else {
            bot.clone()
        };
        fs::write(work.join("MEMORY.md"), memory)?;
    }
    let canonical = bot.canonicalize()?;
    let work = if plan.protect_control {
        canonical.join("work")
    } else {
        canonical.clone()
    };
    super::memory_history::capture(&canonical, &work, None, "orca-import")?;
    if !plan.skills.is_empty() {
        fs::create_dir(bot.join("skills"))?;
        for (name, content) in &plan.skills {
            let directory = bot.join("skills").join(name);
            fs::create_dir(&directory)?;
            fs::write(directory.join("SKILL.md"), content)?;
        }
        bot_tools::skills_text(&bot)?;
        // Launcher adds the actual destination path to skills text, so validate
        // that the final (potentially longer) path will still fit its limit.
        let bytes = plan
            .skills
            .iter()
            .map(|(name, content)| {
                format!(
                    "\n## Compétence {name} (source : {})\n\n{}\n",
                    plan.destination
                        .join("skills")
                        .join(name)
                        .join("SKILL.md")
                        .display(),
                    content.trim()
                )
                .len()
            })
            .sum::<usize>();
        if bytes + 256 > INSTRUCTIONS_LIMIT as usize {
            return Err(
                "Les compétences dépasseraient la taille du contexte à destination.".into(),
            );
        }
    }
    let mut config: Value = super::read_json(&bot.join("bot.json"))?;
    let rules = plan
        .schedules
        .iter()
        .filter_map(|(id, p)| p.rule.as_ref().map(|rule| (id, rule)))
        .collect::<BTreeMap<_, _>>();
    config["triggers"] = serde_json::to_value(rules)?;
    let config_bytes = serde_json::to_vec_pretty(&config)?;
    if config_bytes.len() as u64 + 1 > INSTRUCTIONS_LIMIT {
        return Err("Les règles importées dépassent la taille de bot.json.".into());
    }
    put_json(&bot.join("bot.json"), &config)?;
    let cfg = super::load_config(&bot)?;
    for (name, rule) in &cfg.triggers {
        ops::validate_trigger(&bot, name, rule)?;
    }
    // Retain explicit manual-review rows privately, without turning them into
    // executable commands or injecting their contents into the bot's context.
    let manual = plan
        .schedules
        .iter()
        .filter(|(_, row)| row.manual_review.is_some())
        .collect::<BTreeMap<_, _>>();
    if !manual.is_empty() {
        put_json(&bot.join("orca-import-manual.json"), &manual)?;
    }
    sync_tree(&bot)?;
    sync_dir(stage.path())?;
    publish(&bot, &plan.destination)?;
    sync_dir(parent)?;
    println!(
        "{}",
        json!({"status":"imported", "directory":plan.destination, "revision":revision, "paused_schedules": cfg.triggers.keys().collect::<Vec<_>>(), "manual_review": manual.keys().collect::<Vec<_>>() })
    );
    Ok(())
}
