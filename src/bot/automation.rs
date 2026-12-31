//! Operator commands and wake admission for the existing native bot launcher.
use super::{
    BotConfig, Run, Wake,
    automation_delivery::{self, DeliveryReport, DeliveryStatus, Destination, Envelope},
    chat, launch, load_config, ops, put_json, read_json, run_lock, scheduler, try_run_lock, wake,
    wake_locked, work_and_db,
};
use crate::store::Result;
use clap::Subcommand;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

const CONTROL: &str = "automation-control.json";
const INPUTS: &str = "automation-inputs";

#[derive(Subcommand)]
pub enum AutomationCommand {
    /// Lister les règles et leur état effectif de pause.
    List {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Valider les règles sans les exécuter.
    Validate {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
    },
    /// Suspendre les nouveaux réveils (un déclencheur ou le bot entier).
    Pause {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        trigger: Option<String>,
    },
    /// Réactiver les nouveaux réveils ; les échéances en pause ne sont pas rejouées.
    Resume {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        trigger: Option<String>,
    },
    /// Essayer une règle maintenant, indépendamment de la pause automatique.
    Run {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        trigger: String,
        #[arg(long)]
        event_id: Option<String>,
        #[arg(long, requires = "event_id")]
        event_data: Option<PathBuf>,
        /// Ignorer le pré-check pour ce seul essai.
        #[arg(long)]
        ignore_precheck: bool,
        #[arg(long)]
        json: bool,
    },
    /// Relancer explicitement un réveil échoué/interrompu avec ses données originales.
    Retry {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        run_id: Uuid,
        #[arg(long)]
        json: bool,
    },
    /// Consulter les résultats, notifications et états de livraison.
    Deliveries {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        json: bool,
        /// N'afficher que les notifications locales livrées.
        #[arg(long)]
        notifications: bool,
    },
    /// Relivrer explicitement un résultat non confirmé, sans relancer le moteur.
    RetryDelivery {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        run_id: Uuid,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Control {
    pub bot: Option<bool>,
    #[serde(default)]
    pub triggers: BTreeMap<String, bool>,
}

fn ordinary(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if meta.nlink() != 1 || meta.permissions().mode() & 0o077 != 0 {
                    return Err(
                        format!("Fichier privé sans lien requis : {}.", path.display()).into(),
                    );
                }
            }
            Ok(true)
        }
        Ok(_) => Err(format!("Fichier ordinaire requis : {}.", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn read_control(dir: &Path) -> Result<Control> {
    let path = dir.join(CONTROL);
    if ordinary(&path)? {
        read_json(&path)
    } else {
        Ok(Control::default())
    }
}

pub(super) fn control_lock(dir: &Path) -> Result<File> {
    let path = dir.join(".automation-control.lock");
    ordinary(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).truncate(false).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path)?;
    if !file.metadata()?.is_file() {
        return Err("Le verrou d’automatisation doit être ordinaire.".into());
    }
    ordinary(&path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn set_pause(dir: &Path, trigger: Option<&str>, paused: bool) -> Result<()> {
    let dir = dir.canonicalize()?;
    let _control_lock = control_lock(&dir)?;
    let config = load_config(&dir)?;
    let mut control = read_control(&dir)?;
    let before = match trigger {
        Some(name) => {
            let rule = config.triggers.get(name).ok_or("Déclencheur inconnu.")?;
            control.triggers.get(name).copied().unwrap_or(rule.paused)
        }
        None => control.bot.unwrap_or(config.paused),
    };
    if before != paused {
        match trigger {
            Some(name) => {
                control.triggers.insert(name.to_owned(), paused);
            }
            None => control.bot = Some(paused),
        }
        if paused {
            put_json(&dir.join(CONTROL), &control)?;
            scheduler::discard_pending(&dir, trigger)?;
        } else {
            // While still paused, discard missed slots and the previous pending
            // occurrence. Publishing resume last prevents a stale launch.
            scheduler::discard_pending(&dir, trigger)?;
            put_json(&dir.join(CONTROL), &control)?;
        }
    }
    println!(
        "{} : {}.",
        trigger.unwrap_or(&config.id),
        if paused { "en pause" } else { "réactivé" }
    );
    Ok(())
}

pub(super) struct WakeRequest {
    pub trigger: String,
    pub event_id: Option<String>,
    pub event_data: Option<Value>,
    pub scheduled_at: Option<u64>,
    pub original_at: Option<u64>,
    pub retry_of: Option<Uuid>,
    pub retry_thread: Option<String>,
    pub automatic: bool,
    pub ignore_precheck: bool,
}

impl WakeRequest {
    pub(super) fn from_cli(
        trigger: String,
        event_id: Option<String>,
        data: Option<&Path>,
        immediate: bool,
        ignore_precheck: bool,
    ) -> Result<Self> {
        Ok(Self {
            trigger,
            event_id,
            event_data: data.map(read_event_data).transpose()?,
            scheduled_at: None,
            original_at: None,
            retry_of: None,
            retry_thread: None,
            automatic: !immediate,
            ignore_precheck,
        })
    }
}

fn read_event_data(path: &Path) -> Result<Value> {
    let mut bytes = Vec::new();
    File::open(path)?.take(16_385).read_to_end(&mut bytes)?;
    if bytes.len() > 16_384 {
        return Err("Les données d’événement dépassent 16 Kio.".into());
    }
    let value: Value = serde_json::from_slice(&bytes)?;
    if !value.is_object() {
        return Err("Les données d’événement doivent former un objet JSON.".into());
    }
    Ok(value)
}

pub(super) fn validate_request<'a>(
    config: &'a BotConfig,
    req: &WakeRequest,
) -> Result<&'a ops::Trigger> {
    let rule = config
        .triggers
        .get(&req.trigger)
        .ok_or_else(|| format!("Déclencheur inconnu : {}.", req.trigger))?;
    ops::validate_trigger_shape(&req.trigger, rule)?;
    if (rule.kind == ops::TriggerKind::Event) != req.event_id.is_some() {
        return Err(
            "--event-id est obligatoire pour un événement et interdit pour un planning.".into(),
        );
    }
    if req.event_id.as_ref().is_some_and(|id| {
        id.is_empty()
            || id.len() > 200
            || !id
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
    }) {
        return Err("--event-id invalide : 1 à 200 caractères alphanumériques ou -_.:".into());
    }
    if req.event_data.is_some() && req.event_id.is_none() {
        return Err("Des données nécessitent un événement identifié.".into());
    }
    if req.scheduled_at.is_some() && rule.kind != ops::TriggerKind::Schedule {
        return Err("Échéance incompatible avec le type du déclencheur.".into());
    }
    Ok(rule)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    trigger: String,
    event_id: Option<String>,
    event_data: Option<Value>,
    original_at_unix: u64,
    db: PathBuf,
}

fn input_dir(dir: &Path, create: bool) -> Result<PathBuf> {
    let path = dir.join(INPUTS);
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => super::sync_dir(dir)?,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_dir() {
        return Err("Le dossier des données d’automatisation doit être ordinaire.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("Permissions trop larges sur les données des automatisations.".into());
        }
    }
    Ok(path)
}

pub(super) fn save_input(
    dir: &Path,
    run: &Run,
    event_data: Option<&Value>,
    db: &Path,
) -> Result<()> {
    let path = input_dir(dir, true)?.join(format!("{}.json", run.id));
    let input = Input {
        trigger: run.trigger_name.clone().ok_or("Déclencheur manquant.")?,
        event_id: run.event_id.clone(),
        event_data: event_data.cloned(),
        original_at_unix: run
            .original_at_unix
            .ok_or("Horodatage original manquant.")?,
        db: db.to_owned(),
    };
    let bytes = serde_json::to_vec(&input)?;
    if bytes.len() > 65_536 {
        return Err("Données de reprise trop volumineuses.".into());
    }
    let mut f = NamedTempFile::new_in(path.parent().unwrap())?;
    f.write_all(&bytes)?;
    f.as_file().sync_all()?;
    f.persist_noclobber(&path)?;
    super::sync_dir(path.parent().unwrap())?;
    Ok(())
}

fn read_input(dir: &Path, run: &Run) -> Result<Input> {
    let path = input_dir(dir, false)?.join(format!("{}.json", run.id));
    if !ordinary(&path)? {
        return Err("Les données originales du réveil ne sont pas disponibles.".into());
    }
    let input: Input = read_json(&path)?;
    if Some(&input.trigger) != run.trigger_name.as_ref()
        || input.event_id != run.event_id
        || Some(input.original_at_unix) != run.original_at_unix
        || !input.db.is_absolute()
        || input.event_data.as_ref().is_some_and(|data| {
            !data.is_object() || serde_json::to_vec(data).map_or(true, |v| v.len() > 16_384)
        })
    {
        return Err("Données originales incompatibles avec le journal.".into());
    }
    Ok(input)
}

pub(super) enum ScheduledOutcome {
    Busy,
    Paused,
    Finished,
}

pub(super) fn scheduled_wake(
    dir: &Path,
    db: Option<&Path>,
    trigger: &str,
    at: u64,
) -> Result<ScheduledOutcome> {
    let dir = dir.canonicalize()?;
    let Some(lock) = try_run_lock(&dir)? else {
        return Ok(ScheduledOutcome::Busy);
    };
    let result = scheduled_wake_locked(&dir, db, trigger, at, &lock);
    chat::drain_and_unlock(&dir, lock)?;
    result
}

fn scheduled_wake_locked(
    dir: &Path,
    db: Option<&Path>,
    trigger: &str,
    at: u64,
    lock: &File,
) -> Result<ScheduledOutcome> {
    let config = load_config(dir)?;
    // An already journaled slot is never automatically repeated, even after a
    // crash or failed model. A retry is a separate explicit owner operation.
    let journaled = || -> Result<bool> {
        Ok(ops::history(dir)?
            .iter()
            .any(|r| r.trigger_name.as_deref() == Some(trigger) && r.scheduled_at_unix == Some(at)))
    };
    if journaled()? {
        return Ok(ScheduledOutcome::Finished);
    }
    if !config.triggers.contains_key(trigger)
        || ops::is_paused(dir, &config, trigger)?
        || !scheduler::is_pending(dir, trigger, at)?
    {
        return Ok(ScheduledOutcome::Paused);
    }
    let req = WakeRequest {
        trigger: trigger.into(),
        event_id: None,
        event_data: None,
        scheduled_at: Some(at),
        original_at: Some(at),
        retry_of: None,
        retry_thread: None,
        automatic: true,
        ignore_precheck: false,
    };
    let result = wake_locked(dir, db, Wake::Configured(req), "main", None, lock);
    if journaled()? {
        return Ok(ScheduledOutcome::Finished);
    }
    let cfg = load_config(dir)?;
    if !cfg.triggers.contains_key(trigger)
        || ops::is_paused(dir, &cfg, trigger)?
        || !scheduler::is_pending(dir, trigger, at)?
    {
        return Ok(ScheduledOutcome::Paused);
    }
    result?;
    Err("L’échéance n’a pas de journal d’exécution.".into())
}

fn retry(dir: &Path, db: Option<&Path>, id: Uuid, as_json: bool) -> Result<()> {
    let dir = dir.canonicalize()?;
    let lock = run_lock(&dir)?;
    let result = retry_locked(&dir, db, id, as_json, &lock);
    chat::drain_and_unlock(&dir, lock)?;
    result
}

fn retry_locked(dir: &Path, db: Option<&Path>, id: Uuid, as_json: bool, lock: &File) -> Result<()> {
    let runs = ops::history(dir)?;
    let previous = runs.iter().find(|r| r.id == id).ok_or("Réveil inconnu.")?;
    if !matches!(
        previous.status.as_str(),
        "failed" | "precheck_error" | "running"
    ) || previous.trigger_name.is_none()
    {
        return Err(
            "Seuls les réveils configurés en échec ou interrompus peuvent être relancés.".into(),
        );
    }
    if runs.iter().any(|r| r.retry_of == Some(id)) {
        return Err("Ce réveil a déjà été relancé ; consulte son nouveau journal.".into());
    }
    if automation_delivery::read_recovery(dir, id)?.is_some()
        || automation_delivery::read_report(dir, id)?.is_some()
    {
        return Err("Le moteur a déjà fourni un résultat ; relance seulement sa livraison.".into());
    }
    let input = read_input(dir, previous)?;
    if let Some(db) = db {
        if std::path::absolute(db)? != input.db {
            return Err("La relance doit utiliser la base todo originale.".into());
        }
    }
    let req = WakeRequest {
        trigger: input.trigger,
        event_id: input.event_id,
        event_data: input.event_data,
        scheduled_at: previous.scheduled_at_unix,
        original_at: Some(input.original_at_unix),
        retry_of: Some(id),
        retry_thread: Some(previous.thread.clone()),
        automatic: false,
        ignore_precheck: false,
    };
    wake_locked(
        dir,
        Some(&input.db),
        Wake::Configured(req),
        "main",
        Some(as_json),
        lock,
    )
    .map(|_| ())
}

pub(super) fn deliver_result(
    dir: &Path,
    work: &Path,
    config: &BotConfig,
    lock: &File,
    destination: &Destination,
    envelope: &Envelope,
) -> Result<()> {
    let launch = if matches!(destination, Destination::External { .. }) {
        Some(launch::Launch::prepare(dir, work.to_owned(), config, false)?.hold_lock(lock)?)
    } else {
        None
    };
    let report = automation_delivery::deliver(dir, launch.as_ref(), destination, envelope)?;
    if report.status != DeliveryStatus::Delivered {
        return Err(format!("Résultat conservé (état {:?})", report.status).into());
    }
    Ok(())
}

fn retry_delivery(dir: &Path, db: Option<&Path>, id: Uuid, as_json: bool) -> Result<()> {
    let dir = dir.canonicalize()?;
    let lock = run_lock(&dir)?;
    let result = retry_delivery_locked(&dir, db, id, &lock);
    chat::drain_and_unlock(&dir, lock)?;
    let report = result?;
    if as_json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("Livraison {id} : {:?}.", report.status);
    }
    if report.status != DeliveryStatus::Delivered {
        return Err("La livraison n’a pas abouti ; le résultat est conservé.".into());
    }
    Ok(())
}

fn retry_delivery_locked(
    dir: &Path,
    db: Option<&Path>,
    id: Uuid,
    lock: &File,
) -> Result<DeliveryReport> {
    let config = load_config(dir)?;
    let (delivery, needs_preparation) = match automation_delivery::read_record(dir, id) {
        Ok(Some(delivery)) => (delivery, false),
        primary => match automation_delivery::read_recovery(dir, id)? {
            Some(recovery) => (recovery, true),
            None => {
                return Err(primary
                    .err()
                    .unwrap_or_else(|| "Livraison inconnue.".into()));
            }
        },
    };
    if delivery.envelope.bot_id != config.id {
        return Err("La livraison appartient à un autre bot.".into());
    }
    let mut previous = ops::history(dir)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or("Journal de réveil introuvable.")?;
    if !matches!(previous.status.as_str(), "succeeded" | "running")
        || previous.trigger_name.as_deref() != Some(&delivery.envelope.trigger)
        || previous.thread != delivery.envelope.source_thread
    {
        return Err("Le résultat ne correspond pas au journal d’un tour achevé.".into());
    }
    if needs_preparation {
        automation_delivery::prepare_delivery(dir, &delivery.destination, &delivery.envelope)?;
        if let Err(e) = automation_delivery::clear_recovery(dir, id) {
            eprintln!(
                "Journal de récupération : {}",
                crate::visible(&e.to_string())
            );
        }
    }
    if previous.status == "running" {
        // The envelope can only be prepared after the engine returns a
        // successful result. Recover the exact crash window between envelope
        // publication and final journal update, without rerunning the engine.
        previous.status = "succeeded".into();
        previous.finished_at_unix = Some(delivery.envelope.completed_at_unix);
        put_json(
            &dir.join("runs")
                .join(format!("{}-{}.json", previous.started_at_unix, id)),
            &previous,
        )?;
    }
    if delivery.report.status == DeliveryStatus::Delivered {
        return Err("Ce résultat a déjà été livré.".into());
    }
    let (work, _) = work_and_db(dir, &config, db)?;
    let launch = if matches!(delivery.destination, Destination::External { .. }) {
        Some(launch::Launch::prepare(dir, work, &config, false)?.hold_lock(lock)?)
    } else {
        None
    };
    let result = automation_delivery::retry_delivery(dir, launch.as_ref(), id);
    // Keep the summary consistent with the separate authoritative outbox.
    previous.delivery_error = match &result {
        Ok(report) if report.status == DeliveryStatus::Delivered => None,
        Ok(report) => Some(format!(
            "Relivraison non confirmée (état {:?}, tentative {}).",
            report.status, report.attempts
        )),
        Err(error) => Some(
            format!("Relivraison non confirmée : {error}")
                .chars()
                .take(1024)
                .collect(),
        ),
    };
    if let Ok(report) = &result {
        ops::apply_delivery_status(&mut previous, report);
    }
    put_json(
        &dir.join("runs")
            .join(format!("{}-{}.json", previous.started_at_unix, id)),
        &previous,
    )?;
    result
}

fn show_deliveries(records: &[automation_delivery::DeliveryRecord], as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string(records)?);
    } else {
        for record in records {
            println!(
                "{} {} ({:?})\n{}",
                record.envelope.run_id,
                record.envelope.trigger,
                record.report.status,
                crate::visible(&record.envelope.response)
            );
        }
    }
    Ok(())
}

pub(super) fn thread_results(dir: &Path, thread: &str, as_json: bool) -> Result<()> {
    let records: Vec<_> = automation_delivery::list_deliveries(dir)?
        .into_iter()
        .filter(|r| {
            r.report.status == DeliveryStatus::Delivered
                && matches!(&r.destination, Destination::Thread { thread: name } if name == thread)
        })
        .collect();
    show_deliveries(&records, as_json)
}

pub(super) fn execute(command: AutomationCommand, db: Option<&Path>) -> Result<()> {
    match command {
        AutomationCommand::List { dir, json: as_json } => {
            let dir = dir.canonicalize()?;
            let config = load_config(&dir)?;
            let records = config.triggers.iter().map(|(name, trigger)| -> Result<Value> {
                Ok(json!({"name":name,"rule":trigger,"paused":ops::is_paused(&dir,&config,name)?}))
            }).collect::<Result<Vec<_>>>()?;
            if as_json {
                println!("{}", serde_json::to_string(&records)?);
            } else {
                for r in records {
                    println!(
                        "{} : {}",
                        r["name"],
                        if r["paused"] == true {
                            "en pause"
                        } else {
                            "actif"
                        }
                    );
                }
            }
            Ok(())
        }
        AutomationCommand::Validate { dir } => {
            let dir = dir.canonicalize()?;
            let config = load_config(&dir)?;
            for (name, trigger) in &config.triggers {
                ops::validate_trigger(&dir, name, trigger)?;
            }
            println!("Règles valides.");
            Ok(())
        }
        AutomationCommand::Pause { dir, trigger } => set_pause(&dir, trigger.as_deref(), true),
        AutomationCommand::Resume { dir, trigger } => set_pause(&dir, trigger.as_deref(), false),
        AutomationCommand::Run {
            dir,
            trigger,
            event_id,
            event_data,
            ignore_precheck,
            json: as_json,
        } => wake(
            &dir,
            db,
            Wake::Configured(WakeRequest::from_cli(
                trigger,
                event_id,
                event_data.as_deref(),
                true,
                ignore_precheck,
            )?),
            "main",
            as_json,
        ),
        AutomationCommand::Retry { dir, run_id, json } => retry(&dir, db, run_id, json),
        AutomationCommand::Deliveries {
            dir,
            json,
            notifications,
        } => {
            let dir = dir.canonicalize()?;
            load_config(&dir)?;
            let records: Vec<_> = automation_delivery::list_deliveries(&dir)?
                .into_iter()
                .filter(|r| {
                    !notifications
                        || matches!(r.destination, Destination::Notification)
                            && r.report.status == DeliveryStatus::Delivered
                })
                .collect();
            show_deliveries(&records, json)
        }
        AutomationCommand::RetryDelivery { dir, run_id, json } => {
            retry_delivery(&dir, db, run_id, json)
        }
    }
}
