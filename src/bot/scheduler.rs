//! Owner-host scheduler: UTC cron, persistent per-bot cursor and one pending
//! occurrence per trigger. A scheduled wake's run journal is the final claim;
//! never automatically replay an attempted or interrupted model execution.
use super::{ScheduledOutcome, load_config, ops, put_json, scheduled_wake, unix_time};
use crate::store::Result;
use chrono::{DateTime, Datelike, Timelike, Utc};
use clap::Subcommand;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
    thread::{self, JoinHandle},
    time::Duration,
};

const MINUTE: u64 = 60;
const LOOKBACK: u64 = 7 * 24 * 60 * MINUTE;
const MAX_WORKERS: usize = 4;
const STATE: &str = "scheduler.json";
const LOCK: &str = ".scheduler.lock";

#[derive(Subcommand)]
pub enum SchedulerCommand {
    /// Recenser puis exécuter les échéances dues (une passe, scripts/systemd).
    Tick {
        #[arg(long)]
        root: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Gérer en continu les échéances des bots de cet hôte (UTC).
    Serve {
        #[arg(long)]
        root: PathBuf,
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=60))]
        interval_seconds: u64,
    },
}

fn utc() -> String {
    "UTC".into()
}

/// The timezone is explicit and deliberately restricted to UTC to keep DST
/// ambiguities and OS-local timezone differences out of persistent identities.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Schedule {
    pub cron: String,
    #[serde(default = "utc")]
    timezone: String,
}

impl Schedule {
    pub(super) fn validate(&self) -> Result<()> {
        self.parse().map(|_| ())
    }

    fn parse(&self) -> Result<Cron> {
        if self.timezone != "UTC" {
            return Err("Le planning intégré utilise uniquement timezone UTC.".into());
        }
        Cron::parse(&self.cron)
    }
}

#[derive(Debug)]
struct Field {
    mask: u64,
    wildcard: bool,
}

impl Field {
    fn parse(text: &str, low: u32, high: u32, sunday: bool) -> Result<Self> {
        let invalid = || format!("Champ cron invalide : {text} ({low}–{high}).");
        let mut mask = 0u64;
        let num = |s: &str| -> Result<u32> {
            if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
                return Err(invalid().into());
            }
            let n = s.parse::<u32>().map_err(|_| invalid())?;
            if !(low..=high).contains(&n) {
                return Err(invalid().into());
            }
            Ok(n)
        };
        for part in text.split(',') {
            let (base, step) = match part.split_once('/') {
                Some((base, step)) => {
                    if step.is_empty() || !step.bytes().all(|c| c.is_ascii_digit()) {
                        return Err(invalid().into());
                    }
                    let step = step.parse::<u32>().map_err(|_| invalid())?;
                    if step == 0 {
                        return Err(invalid().into());
                    }
                    (base, step)
                }
                None => (part, 1),
            };
            let (start, end) = if base == "*" {
                (low, high)
            } else if let Some((a, b)) = base.split_once('-') {
                (num(a)?, num(b)?)
            } else {
                let a = num(base)?;
                (a, if part.contains('/') { high } else { a })
            };
            if start > end {
                return Err(invalid().into());
            }
            let mut n = start;
            loop {
                mask |= 1u64 << if sunday && n == 7 { 0 } else { n };
                match n.checked_add(step) {
                    Some(next) if next <= end => n = next,
                    _ => break,
                }
            }
        }
        Ok(Self {
            mask,
            wildcard: text.starts_with('*'),
        })
    }

    fn contains(&self, n: u32) -> bool {
        self.mask & (1u64 << n) != 0
    }
}

#[derive(Debug)]
struct Cron {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

impl Cron {
    fn parse(text: &str) -> Result<Self> {
        let fields = text.split_whitespace().collect::<Vec<_>>();
        if fields.len() != 5 || text.len() > 1024 {
            return Err("Le cron doit contenir 5 champs numériques (minute heure jour mois jour-semaine), UTC.".into());
        }
        Ok(Self {
            minute: Field::parse(fields[0], 0, 59, false)?,
            hour: Field::parse(fields[1], 0, 23, false)?,
            day: Field::parse(fields[2], 1, 31, false)?,
            month: Field::parse(fields[3], 1, 12, false)?,
            weekday: Field::parse(fields[4], 0, 7, true)?,
        })
    }

    fn matches(&self, minute: u64) -> bool {
        let Ok(seconds) = i64::try_from(minute) else {
            return false;
        };
        let Some(date) = DateTime::<Utc>::from_timestamp(seconds, 0) else {
            return false;
        };
        let dom = self.day.contains(date.day());
        let dow = self.weekday.contains(date.weekday().num_days_from_sunday());
        // Vixie cron: if either day field begins with *, both conditions
        // must match; otherwise one of the two suffices.
        let day = if self.day.wildcard || self.weekday.wildcard {
            dom && dow
        } else {
            dom || dow
        };
        day && self.minute.contains(date.minute())
            && self.hour.contains(date.hour())
            && self.month.contains(date.month())
    }

    fn latest(&self, after: Option<u64>, now: u64) -> Option<u64> {
        let lower = after.map_or(now, |last| last.saturating_add(MINUTE));
        let lower = lower.max(now.saturating_sub(LOOKBACK));
        if lower > now {
            return None;
        }
        let mut at = now;
        loop {
            if self.matches(at) {
                return Some(at);
            }
            match at.checked_sub(MINUTE) {
                Some(previous) if previous >= lower => at = previous,
                _ => return None,
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct State {
    triggers: BTreeMap<String, Cursor>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    schedule: Schedule,
    checked_at_unix: u64,
    pending_at_unix: Option<u64>,
}

fn floor_minute(now: u64) -> u64 {
    now / MINUTE * MINUTE
}

fn lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    match fs::symlink_metadata(&path) {
        Ok(m) if !m.is_file() => {
            return Err("Le verrou du planning doit être un fichier ordinaire.".into());
        }
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let file = options.open(path)?;
    FileExt::lock_exclusive(&file)?;
    Ok(file)
}

fn read_state(dir: &Path) -> Result<State> {
    let path = dir.join(STATE);
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() && m.len() <= 1_048_576 => {
            Ok(serde_json::from_reader(File::open(&path)?)?)
        }
        Ok(m) if m.is_file() => Err("scheduler.json dépasse 1 Mio.".into()),
        Ok(_) => Err("scheduler.json doit être un fichier ordinaire.".into()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(e.into()),
    }
}

/// Called by operator pause/resume. Do not retain due work from the time
/// covered by an intentional pause, even if the scheduler itself was stopped.
pub(super) fn discard_pending(dir: &Path, trigger: Option<&str>) -> Result<()> {
    let config = load_config(dir)?;
    let _lock = lock(dir)?;
    let minute = floor_minute(unix_time()?);
    let mut state = read_state(dir)?;
    state
        .triggers
        .retain(|name, _| trigger.is_some_and(|t| t != name) || config.triggers.contains_key(name));
    for (name, value) in config.triggers {
        if let Some(schedule) = value.schedule {
            if trigger.is_some_and(|t| t != name) {
                continue;
            }
            state.triggers.insert(
                name,
                Cursor {
                    schedule,
                    checked_at_unix: minute,
                    pending_at_unix: None,
                },
            );
        }
    }
    put_json(&dir.join(STATE), &state)
}

/// Revalidated by the launcher at its model admission boundary under the run
/// lock. The old pending occurrence may have been canceled by pause/resume or
/// changed scheduling while this worker was waiting to start.
pub(super) fn is_pending(dir: &Path, trigger: &str, at: u64) -> Result<bool> {
    let config = load_config(dir)?;
    let _lock = lock(dir)?;
    let state = read_state(dir)?;
    Ok(state.triggers.get(trigger).is_some_and(|c| {
        config
            .triggers
            .get(trigger)
            .and_then(|t| t.schedule.as_ref())
            == Some(&c.schedule)
            && c.pending_at_unix == Some(at)
    }))
}

/// Compute due work and persist before handing it to the launcher. Keep the
/// first pending occurrence while busy; additionally missed slots coalesce
/// into it. If idle after downtime, use the most recent matching slot within
/// seven days. The first observation of a new schedule only checks this minute.
fn plan(dir: &Path, now: u64) -> Result<Vec<(String, u64)>> {
    let minute = floor_minute(now);
    let config = load_config(dir)?;
    if !config
        .triggers
        .values()
        .any(|t| t.kind == ops::TriggerKind::Schedule && t.schedule.is_some())
        && !dir.join(STATE).try_exists()?
    {
        return Ok(Vec::new());
    }
    let _lock = lock(dir)?;
    // is_paused reads an atomic sidecar without acquiring its control lock.
    let config = load_config(dir)?;
    let mut paused = BTreeMap::new();
    for (name, trigger) in &config.triggers {
        if trigger.kind == ops::TriggerKind::Schedule && trigger.schedule.is_some() {
            paused.insert(name.clone(), ops::is_paused(dir, &config, name)?);
        }
    }
    let mut state = read_state(dir)?;
    let original = state.clone();
    state.triggers.retain(|name, _| paused.contains_key(name));
    let mut due = Vec::new();
    for (name, is_paused) in paused {
        let schedule = config.triggers[&name].schedule.as_ref().unwrap();
        let cron = schedule.parse()?;
        let cursor = state
            .triggers
            .entry(name.clone())
            .or_insert_with(|| Cursor {
                schedule: schedule.clone(),
                checked_at_unix: minute,
                pending_at_unix: if is_paused || !cron.matches(minute) {
                    None
                } else {
                    Some(minute)
                },
            });
        if cursor.schedule != *schedule {
            cursor.schedule = schedule.clone();
            cursor.checked_at_unix = minute;
            cursor.pending_at_unix = if is_paused || !cron.matches(minute) {
                None
            } else {
                Some(minute)
            };
        }
        if is_paused {
            cursor.pending_at_unix = None;
        } else if cursor.pending_at_unix.is_none() {
            cursor.pending_at_unix = cron.latest(Some(cursor.checked_at_unix), minute);
        }
        // A backward clock jump must not replay slots already considered.
        cursor.checked_at_unix = cursor.checked_at_unix.max(minute);
        if let Some(at) = cursor.pending_at_unix {
            due.push((name, at));
        }
    }
    if state != original {
        put_json(&dir.join(STATE), &state)?;
    }
    // Deterministic FIFO between trigger names at the same instant.
    due.sort_by(|(a, at), (b, bt)| (at, a).cmp(&(bt, b)));
    Ok(due)
}

fn finish(dir: &Path, trigger: &str, at: u64) -> Result<()> {
    let _lock = lock(dir)?;
    let mut state = read_state(dir)?;
    if let Some(cursor) = state
        .triggers
        .get_mut(trigger)
        .filter(|c| c.pending_at_unix == Some(at))
    {
        cursor.pending_at_unix = None;
        put_json(&dir.join(STATE), &state)?;
    }
    Ok(())
}

#[derive(Serialize)]
struct Report {
    directory: PathBuf,
    events: Vec<serde_json::Value>,
    error: Option<String>,
}

fn process(dir: PathBuf, db: Option<&Path>, now: u64) -> Report {
    let mut report = Report {
        directory: dir.clone(),
        events: Vec::new(),
        error: None,
    };
    let due = match plan(&dir, now) {
        Ok(due) => due,
        Err(error) => {
            report.error = Some(error.to_string());
            return report;
        }
    };
    for (trigger, at) in due {
        let event = match scheduled_wake(&dir, db, &trigger, at) {
            Ok(ScheduledOutcome::Busy) => {
                json!({"trigger":trigger,"scheduled_at_unix":at,"status":"busy"})
            }
            Ok(ScheduledOutcome::Paused) => {
                if let Err(e) = finish(&dir, &trigger, at) {
                    report.error = Some(e.to_string());
                    break;
                }
                json!({"trigger":trigger,"scheduled_at_unix":at,"status":"paused"})
            }
            Ok(ScheduledOutcome::Finished) => {
                if let Err(e) = finish(&dir, &trigger, at) {
                    report.error = Some(e.to_string());
                    break;
                }
                json!({"trigger":trigger,"scheduled_at_unix":at,"status":"finished"})
            }
            Err(e) => {
                // No guaranteed journal claim: retain persisted pending work.
                // If a run WAS journaled, scheduled_wake deduplicates next time.
                json!({"trigger":trigger,"scheduled_at_unix":at,"status":"error","error":e.to_string()})
            }
        };
        report.events.push(event);
    }
    report
}

fn directories(root: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && fs::symlink_metadata(entry.path().join("bot.json")).is_ok_and(|m| m.is_file())
        {
            dirs.push(entry.path());
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn print_reports(reports: &[Report], as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string(reports)?);
    } else {
        for report in reports {
            if let Some(e) = &report.error {
                eprintln!("Planning {} : {e}", report.directory.display());
            }
            for event in &report.events {
                println!("{} {event}", report.directory.display());
            }
        }
    }
    Ok(())
}

fn tick(root: &Path, db: Option<&Path>, as_json: bool) -> Result<()> {
    let now = unix_time()?;
    let dirs = directories(root)?;
    let worker_count = dirs.len().min(MAX_WORKERS);
    let queue = Mutex::new(VecDeque::from(dirs));
    let mut reports = thread::scope(|scope| {
        let handles: Vec<_> = (0..worker_count)
            .map(|_| {
                scope.spawn(|| {
                    let mut reports = Vec::new();
                    loop {
                        let next = queue
                            .lock()
                            .map_err(|_| "File du planning inaccessible.")?
                            .pop_front();
                        let Some(dir) = next else {
                            break;
                        };
                        reports.push(process(dir, db, now));
                    }
                    Ok::<_, &str>(reports)
                })
            })
            .collect();
        let mut reports = Vec::new();
        for handle in handles {
            reports.extend(
                handle
                    .join()
                    .map_err(|_| "Worker de planning interrompu.")??,
            );
        }
        Ok::<_, &str>(reports)
    })?;
    reports.sort_by(|a, b| a.directory.cmp(&b.directory));
    print_reports(&reports, as_json)?;
    if reports
        .iter()
        .any(|r| r.error.is_some() || r.events.iter().any(|e| e["status"] == "error"))
    {
        return Err(
            "Une ou plusieurs échéances n'ont pas pu être traitées ; consulte le rapport.".into(),
        );
    }
    Ok(())
}

fn serve(root: &Path, db: Option<&Path>, interval_seconds: u64) -> Result<()> {
    let mut workers: BTreeMap<PathBuf, JoinHandle<Report>> = BTreeMap::new();
    // Rotate bots when the configured worker limit is saturated. A long
    // engine turn occupies just one worker; the remaining workers keep ticking.
    let mut after: Option<PathBuf> = None;
    loop {
        let finished: Vec<_> = workers
            .iter()
            .filter(|(_, h)| h.is_finished())
            .map(|(dir, _)| dir.clone())
            .collect();
        for dir in finished {
            let report = workers
                .remove(&dir)
                .unwrap()
                .join()
                .map_err(|_| "Worker de planning interrompu.")?;
            print_reports(&[report], false)?;
        }
        let mut dirs = directories(root)?;
        if let Some(previous) = &after {
            let pivot = dirs.partition_point(|dir| dir <= previous);
            dirs.rotate_left(pivot);
        }
        for dir in dirs {
            if workers.len() == MAX_WORKERS {
                break;
            }
            if let std::collections::btree_map::Entry::Vacant(entry) = workers.entry(dir.clone()) {
                let db = db.map(Path::to_path_buf);
                let now = unix_time()?;
                let worker_dir = dir.clone();
                let handle = thread::Builder::new()
                    .name("botinuum-scheduler".into())
                    .spawn(move || process(worker_dir, db.as_deref(), now))?;
                after = Some(dir.clone());
                entry.insert(handle);
            }
        }
        thread::sleep(Duration::from_secs(interval_seconds));
    }
}

pub(super) fn execute(command: SchedulerCommand, db: Option<&Path>) -> Result<()> {
    // Resolve a relative external todo DB before worker starts. Each bot
    // otherwise uses the launcher-selected DB/profile as usual.
    let db = db.map(std::path::absolute).transpose()?;
    match command {
        SchedulerCommand::Tick { root, json } => tick(&root.canonicalize()?, db.as_deref(), json),
        SchedulerCommand::Serve {
            root,
            interval_seconds,
        } => serve(&root.canonicalize()?, db.as_deref(), interval_seconds),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> u64 {
        chrono::NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(hour, minute, 0)
            .unwrap()
            .and_utc()
            .timestamp()
            .try_into()
            .unwrap()
    }

    #[test]
    fn cron_numeric_ranges_lists_steps_days_and_sunday_alias() {
        let cron = Cron::parse("0,15,30-50/10 8-10 * 12 1-5").unwrap();
        assert!(cron.matches(at(2026, 12, 28, 8, 40)));
        assert!(!cron.matches(at(2026, 12, 27, 8, 40)));
        assert!(!cron.matches(at(2026, 12, 28, 8, 45)));
        assert!(!cron.matches(at(2026, 11, 30, 8, 40)));
        assert!(
            Cron::parse("0 8 * * 7")
                .unwrap()
                .matches(at(2026, 12, 27, 8, 0))
        );
        let both = Cron::parse("0 8 27 * 1").unwrap();
        assert!(both.matches(at(2026, 12, 27, 8, 0)));
        assert!(both.matches(at(2026, 12, 28, 8, 0)));
        assert!(!both.matches(at(2026, 12, 29, 8, 0)));
    }

    #[test]
    fn rejects_invalid_cron_or_timezone() {
        for invalid in [
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * * 8",
            "*/0 * * * *",
            "12-1 * * * *",
            "1,,2 * * * *",
            "@daily",
            "0 0 * * Mon",
        ] {
            assert!(Cron::parse(invalid).is_err(), "accepted {invalid}");
        }
        let schedule = Schedule {
            cron: "* * * * *".into(),
            timezone: "Europe/Paris".into(),
        };
        assert!(schedule.validate().is_err());
    }

    #[test]
    fn latest_coalesces_restart_and_rejects_repeated_or_backward_minutes() {
        let cron = Cron::parse("*/5 * * * *").unwrap();
        let start = at(2026, 12, 29, 7, 0);
        assert_eq!(cron.latest(None, start), Some(start));
        assert_eq!(cron.latest(Some(start), start), None);
        assert_eq!(cron.latest(Some(start + 60), start), None);
        assert_eq!(
            cron.latest(Some(start), start + 11 * 60),
            Some(start + 10 * 60)
        );
        let old = Cron::parse("0 0 1 1 *").unwrap();
        assert_eq!(old.latest(Some(at(2025, 1, 1, 0, 0)), start), None);
    }
}
