//! Owner-only dashboard. Same Botinuum domain operations as the CLI; no
//! arbitrary command, file path or transcript endpoint is exposed.
use super::{
    automation_delivery, automation_proposals, chat, chat_queue, group, load_config,
    memory_maintenance, ops,
    organization::{self, Roster},
    task_decisions, try_run_lock, work_and_db,
};
use crate::store::{self, Result};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use clap::Args;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

const MAX_REQUEST: usize = 96 * 1024;
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const HISTORY_LIMIT: usize = 60;
const TEXT_LIMIT: usize = 8192;

#[derive(Args)]
pub struct WebCommand {
    /// Fichier de roster choisi par le propriétaire, préalablement initialisé.
    #[arg(long)]
    file: PathBuf,
    /// Port HTTP local (0 choisit un port libre). Aucun bind public.
    #[arg(long, default_value_t = 8787)]
    port: u16,
}

#[derive(Clone)]
struct Dashboard {
    file: PathBuf,
    db: Option<PathBuf>,
    token: Arc<str>,
    reads: Arc<Semaphore>,
    writes: Arc<Semaphore>,
    workers: Arc<Semaphore>,
}

pub(super) fn serve(args: WebCommand, db: Option<&Path>) -> Result<()> {
    if !fs::symlink_metadata(&args.file)?.is_file() {
        return Err("Le roster doit être un fichier ordinaire déjà créé par bot roster.".into());
    }
    let file = organization::roster_path(&args.file)?;
    Roster::load(&file)?;
    let db = db.map(std::path::absolute).transpose()?;
    // Two independently generated v4 UUIDs: 244 unpredictable bits. This
    // ephemeral credential is printed only once for the operator, never in URLs.
    let token: Arc<str> = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()).into();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async move {
        let listener =
            tokio::net::TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, args.port))
                .await?;
        let state = Dashboard {
            file,
            db,
            token,
            reads: Arc::new(Semaphore::new(8)),
            writes: Arc::new(Semaphore::new(4)),
            workers: Arc::new(Semaphore::new(4)),
        };
        println!(
            "Botinuum : http://127.0.0.1:{}",
            listener.local_addr()?.port()
        );
        println!(
            "Code d'accès temporaire (à saisir dans le navigateur) : {}",
            state.token
        );
        std::io::stdout().flush()?;
        axum::serve(listener, Router::new().fallback(handle).with_state(state)).await?;
        Ok(())
    })
}

fn response(status: StatusCode, content_type: &'static str, body: impl Into<Body>) -> Response {
    let mut res = Response::new(body.into());
    *res.status_mut() = status;
    for (name, value) in [
        ("content-type", content_type),
        ("cache-control", "no-store"),
        (
            "content-security-policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; connect-src 'self'; font-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
        ),
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "permissions-policy",
            "camera=(), microphone=(), geolocation=()",
        ),
    ] {
        res.headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    res
}
fn json_response(status: StatusCode, value: &Value) -> Response {
    let bytes =
        serde_json::to_vec(value).unwrap_or_else(|_| b"{\"error\":\"JSON invalide\"}".to_vec());
    if bytes.len() > MAX_RESPONSE {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Trop de données pour le tableau de bord ; consulte la CLI.",
        );
    }
    response(status, "application/json; charset=utf-8", bytes)
}
fn error(status: StatusCode, message: impl AsRef<str>) -> Response {
    json_response(status, &json!({"error": crate::visible(message.as_ref())}))
}

fn one_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        None
    } else {
        Some(first)
    }
}

/// The bind is loopback-only, but Host validation also rejects DNS rebinding.
/// A local SSH forward may intentionally remap the port; validate the literal
/// host and the browser Origin instead of insisting on the server's port.
fn local_host(headers: &HeaderMap) -> Option<&str> {
    let host = one_header(headers, header::HOST)?;
    let (name, port) = match host.split_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    if !matches!(name, "127.0.0.1" | "localhost")
        || port.is_some_and(|p| {
            p.is_empty()
                || !p.bytes().all(|b| b.is_ascii_digit())
                || p.parse::<u16>().is_err()
                || p == "0"
        })
    {
        return None;
    }
    Some(host)
}
fn authorized(headers: &HeaderMap, token: &str) -> bool {
    one_header(headers, header::AUTHORIZATION)
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|provided| bool::from(provided.as_bytes().ct_eq(token.as_bytes())))
}

async fn handle(State(state): State<Dashboard>, req: Request) -> Response {
    let Some(host) = local_host(req.headers()) else {
        return error(StatusCode::FORBIDDEN, "Hôte local requis.");
    };
    if req.headers().contains_key(header::ORIGIN)
        && one_header(req.headers(), header::ORIGIN) != Some(format!("http://{host}").as_str())
    {
        return error(StatusCode::FORBIDDEN, "Origine différente refusée.");
    }
    // Browser Fetch Metadata adds defense in depth; command-line HTTP clients
    // can omit it, but never bypass bearer authentication.
    if req
        .headers()
        .get("sec-fetch-site")
        .is_some_and(|v| v == "cross-site")
    {
        return error(StatusCode::FORBIDDEN, "Origine différente refusée.");
    }
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    if method == Method::GET {
        let asset = match path.as_str() {
            "/" => Some(("text/html; charset=utf-8", include_str!("web/index.html"))),
            "/style.css" => Some(("text/css; charset=utf-8", include_str!("web/style.css"))),
            "/app.js" => Some(("text/javascript; charset=utf-8", include_str!("web/app.js"))),
            _ => None,
        };
        if let Some((content_type, text)) = asset {
            return response(StatusCode::OK, content_type, text);
        }
    }
    if !path.starts_with("/api/") {
        return error(StatusCode::NOT_FOUND, "Page inconnue.");
    }
    if !authorized(req.headers(), &state.token) {
        return error(StatusCode::UNAUTHORIZED, "Code d'accès invalide ou absent.");
    }
    if method != Method::GET && method != Method::POST {
        return error(StatusCode::METHOD_NOT_ALLOWED, "Méthode refusée.");
    }
    let query = req.uri().query().map(str::to_owned);
    let body = if method == Method::POST {
        let content_type = one_header(req.headers(), header::CONTENT_TYPE);
        if !content_type.is_some_and(|s| {
            s.split(';')
                .next()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        }) {
            return error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "Un objet JSON est requis.",
            );
        }
        match tokio::time::timeout(
            Duration::from_secs(5),
            to_bytes(req.into_body(), MAX_REQUEST),
        )
        .await
        {
            Ok(Ok(bytes)) => bytes.to_vec(),
            Ok(Err(_)) => {
                return error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "Requête trop grande ou invalide.",
                );
            }
            Err(_) => return error(StatusCode::REQUEST_TIMEOUT, "Délai de lecture dépassé."),
        }
    } else {
        Vec::new()
    };
    let semaphore = if method == Method::GET {
        &state.reads
    } else {
        &state.writes
    };
    let Ok(permit) = semaphore.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Trop de requêtes simultanées ; réessaie.",
        );
    };
    // Blocking filesystem/SQLite/engine operations off the HTTP reactor. Once
    // admitted, do not cancel on a dropped browser connection (durable IDs).
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match dispatch(&state, &method, &path, query.as_deref(), &body) {
            Ok(value) => json_response(StatusCode::OK, &value),
            Err(err) => error(StatusCode::BAD_REQUEST, err.to_string()),
        }
    })
    .await
    {
        Ok(res) => res,
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Opération interrompue ; vérifie l'état avant de réessayer.",
        ),
    }
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    Ok(serde_json::from_slice(body)?)
}
fn id_valid(id: &str) -> Result<()> {
    if !crate::valid_bot_name(id) {
        return Err("Identifiant invalide.".into());
    }
    Ok(())
}
fn bounded(text: &str, max: usize) -> String {
    let text = crate::visible(text);
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[Contenu tronqué ; historique complet en CLI.]",
        &text[..end]
    )
}
fn bot_summary(roster: &Roster, id: &str) -> Result<Value> {
    let entry = roster.bots.get(id).ok_or("Bot non inscrit.")?;
    let dir = roster.bot_dir(id)?;
    let config = load_config(&dir)?;
    let soul = dir.join("SOUL.md");
    let mission = if fs::symlink_metadata(&soul).is_ok_and(|m| m.is_file()) {
        bounded(&super::read_text(&soul)?, 2048)
    } else {
        String::new()
    };
    let info = ops::inspect(&dir, &config)?;
    Ok(
        json!({"id":id,"name":id,"mission":mission,"folder":entry.folder,"favorite":entry.favorite,"agent":info["agent"],"paused":info["paused"],"status":info["status"],"profile":info["profile"],"protectControl":info["protectControl"]}),
    )
}
fn roster_summary(state: &Dashboard, roster: &Roster) -> Result<Value> {
    let mut folders = BTreeSet::new();
    let bots = roster.bots.iter().map(|(id, entry)| {
        if let Some(folder) = &entry.folder { folders.insert(folder.clone()); }
        bot_summary(roster, id).unwrap_or_else(|e| json!({"id":id,"name":id,"folder":entry.folder,"favorite":entry.favorite,"status":"unavailable","error":e.to_string()}))
    }).collect::<Vec<_>>();
    let mut groups = group::summaries(&state.file)?;
    for g in &mut groups {
        if let Some(id) = g["id"].as_str().map(str::to_owned) {
            g["name"] = json!(id);
            if let Some(p) = roster.groups.get(&id) {
                if let Some(folder) = &p.folder {
                    folders.insert(folder.clone());
                }
                g["folder"] = json!(p.folder);
                g["favorite"] = json!(p.favorite);
            } else {
                g["favorite"] = json!(false);
            }
        }
    }
    Ok(json!({"bots":bots,"groups":groups,"folders":folders}))
}
fn bot_details(
    state: &Dashboard,
    roster: &Roster,
    id: &str,
    selected_item: Option<i64>,
) -> Result<Value> {
    let dir = roster.bot_dir(id)?;
    let config = load_config(&dir)?;
    let mut threads = chat::list(&dir, &config)?;
    for thread in &mut threads {
        let name = thread["name"].as_str().ok_or("Fil sans nom.")?;
        let dir_arg = shlex::try_quote(dir.to_str().ok_or("Chemin non UTF-8.")?)?;
        let thread_arg = shlex::try_quote(name)?;
        let db_arg = state
            .db
            .as_ref()
            .map(|p| -> Result<String> {
                Ok(format!(
                    " --db {}",
                    shlex::try_quote(p.to_str().ok_or("Base non UTF-8.")?)?
                ))
            })
            .transpose()?
            .unwrap_or_default();
        thread["native_command"] = json!(format!(
            "botinuum{db_arg} bot chat open --dir {dir_arg} --thread {thread_arg}"
        ));
    }
    let all_runs = ops::history(&dir)?;
    let run_count = all_runs.len();
    let mut history: Vec<_> = all_runs.into_iter().take(HISTORY_LIMIT).collect();
    for run in &mut history {
        ops::refresh_delivery(&dir, run)?;
    }
    let guard = chat_queue::lock(&dir)?;
    let all_queue = chat_queue::records(&dir)?;
    let queue_count = all_queue.len();
    let mut queue = all_queue.into_iter().rev().take(HISTORY_LIMIT).map(|r| json!({"id":r.pending.id,"thread":r.pending.thread,"prompt":bounded(&r.pending.prompt,TEXT_LIMIT),"status":r.status,"details":r.details.as_deref().map(|v|bounded(v,TEXT_LIMIT)),"queued_at_unix":r.queued_at_unix,"finished_at_unix":r.finished_at_unix,"retry_of":r.retry_of})).collect::<Vec<_>>();
    queue.reverse();
    drop(guard);
    let (_, db) = work_and_db(&dir, &config, state.db.as_deref())?;
    let mut selected_item_error = None;
    let (items, selected) = if db.exists() {
        let connection = store::open_checked(&db)?;
        let mut rows = store::list_limited(&connection, &config.id, None, 100)?;
        let selected = if let Some(item) = selected_item {
            match store::get(&connection, &config.id, item) {
                Ok(item) => {
                    rows.retain(|i| i.id != item.id);
                    rows.insert(0, item.clone());
                    rows.truncate(100);
                    Some(item.id)
                }
                Err(e) => {
                    selected_item_error = Some(crate::visible(&e.to_string()));
                    None
                }
            }
        } else {
            None
        };
        (rows.into_iter().map(|i|json!({"id":i.id,"title":bounded(&i.title,512),"state":i.state,"priority":i.priority,"waiting":i.waiting,"incoming":i.incoming,"brief":(Some(i.id)==selected).then(||bounded(&i.brief,2048)),"notes":(Some(i.id)==selected).then(||bounded(&i.notes,2048))})).collect::<Vec<_>>(), selected)
    } else {
        if selected_item.is_some() {
            selected_item_error = Some("Cette tâche n'existe plus.".into());
        }
        (Vec::new(), None)
    };
    let results = automation_delivery::list_deliveries(&dir)?.into_iter().filter_map(|r| {
        if let (automation_delivery::DeliveryStatus::Delivered, automation_delivery::Destination::Thread {thread}) = (r.report.status, r.destination) {
            return Some(json!({"thread":thread,"run_id":r.envelope.run_id,"trigger":r.envelope.trigger,"completed_at_unix":r.envelope.completed_at_unix,"response":bounded(&r.envelope.response,TEXT_LIMIT)}));
        }
        None
    }).take(HISTORY_LIMIT).collect::<Vec<_>>();
    Ok(
        json!({"threads":threads,"history":history,"queue":queue,"items":items,"selected_item":selected,"selected_item_error":selected_item_error,"results":results,"history_count":run_count,"queue_count":queue_count,"history_limit":HISTORY_LIMIT,"history_scope":"Messages Botinuum et résultats livrés ; métadonnées des tours natifs. Les transcripts natifs complets restent dans leur moteur."}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    thread: String,
    prompt: String,
    request_id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Name {
    name: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupSend {
    prompt: String,
    recipients: Vec<String>,
    request_id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GroupCreate {
    id: String,
    members: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Retry {
    request_id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    bot: String,
    #[serde(rename = "type")]
    kind: String,
    id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resolve {
    bot: String,
    #[serde(rename = "type")]
    kind: String,
    id: Uuid,
    expect: String,
    action: String,
    answer: Option<String>,
}

fn begin_worker(dir: PathBuf, lock: File, permit: OwnedSemaphorePermit) -> bool {
    std::thread::Builder::new()
        .name("botinuum-web-turn".into())
        .spawn(move || {
            let _permit = permit;
            if let Err(e) = chat::drain_and_unlock(&dir, lock) {
                eprintln!(
                    "File du tableau de bord : {}",
                    crate::visible(&e.to_string())
                );
            }
        })
        .is_ok()
}
fn send(state: &Dashboard, roster: &Roster, id: &str, data: Send) -> Result<Value> {
    let dir = roster.bot_dir(id)?;
    let queue = chat_queue::lock(&dir)?;
    let config = load_config(&dir)?;
    let (_, db) = work_and_db(&dir, &config, state.db.as_deref())?;
    chat::state_path(&dir, &config, &data.thread, false)?;
    let lock = try_run_lock(&dir)?;
    let permit = if lock.is_some() {
        Some(
            state
                .workers
                .clone()
                .try_acquire_owned()
                .map_err(|_| "Quatre réveils web sont déjà actifs ; réessaie.")?,
        )
    } else {
        None
    };
    let message_id =
        chat_queue::enqueue_id(&dir, &data.thread, &data.prompt, Some(&db), data.request_id)?;
    let record = chat_queue::record(&dir, message_id)?.ok_or("Message absent de la file.")?;
    drop(queue);
    let worker_started = if let (Some(lock), Some(permit)) = (lock, permit) {
        begin_worker(dir, lock, permit)
    } else {
        false
    };
    Ok(json!({"id":message_id,"status":record.status,"worker_started":worker_started}))
}
fn drain(state: &Dashboard, roster: &Roster, id: &str) -> Result<Value> {
    let dir = roster.bot_dir(id)?;
    let _queue = chat_queue::lock(&dir)?;
    let Some(lock) = try_run_lock(&dir)? else {
        return Ok(json!({"status":"busy"}));
    };
    let permit = state
        .workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| "Quatre réveils web sont déjà actifs ; réessaie.")?;
    if !begin_worker(dir, lock, permit) {
        return Err("Impossible de démarrer le traitement de la file.".into());
    }
    Ok(json!({"status":"started"}))
}

fn preview(state: &Dashboard, roster: &Roster, data: Decision) -> Result<Value> {
    let dir = roster.bot_dir(&data.bot)?;
    let mut out = Vec::new();
    match data.kind.as_str() {
        "question" => task_decisions::execute_to(
            task_decisions::TaskCommand::Preview { dir, id: data.id },
            state.db.as_deref(),
            &mut out,
        )?,
        "automation" => automation_proposals::execute_to(
            automation_proposals::ProposalCommand::Preview { dir, id: data.id },
            state.db.as_deref(),
            &mut out,
        )?,
        "memory" => memory_maintenance::execute_to(
            memory_maintenance::MaintenanceCommand::Preview { dir, id: data.id },
            &mut out,
        )?,
        _ => return Err("Type de décision inconnu.".into()),
    }
    Ok(serde_json::from_slice(&out)?)
}
fn resolve(state: &Dashboard, roster: &Roster, data: Resolve) -> Result<Value> {
    let dir = roster.bot_dir(&data.bot)?;
    if data.expect.len() != 64 || !data.expect.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Révision d'aperçu invalide.".into());
    }
    let mut out = Vec::new();
    let id = data.id;
    let expect = data.expect;
    match (data.kind.as_str(), data.action.as_str()) {
        ("question", "approve") => task_decisions::execute_to(
            task_decisions::TaskCommand::Answer {
                dir,
                id,
                expect,
                text: data.answer.ok_or("Réponse requise.")?,
            },
            state.db.as_deref(),
            &mut out,
        )?,
        ("question", "reject") => task_decisions::execute_to(
            task_decisions::TaskCommand::Dismiss { dir, id, expect },
            state.db.as_deref(),
            &mut out,
        )?,
        ("automation", "approve") => automation_proposals::execute_to(
            automation_proposals::ProposalCommand::Apply { dir, id, expect },
            state.db.as_deref(),
            &mut out,
        )?,
        ("automation", "reject") => automation_proposals::execute_to(
            automation_proposals::ProposalCommand::Reject { dir, id, expect },
            state.db.as_deref(),
            &mut out,
        )?,
        ("memory", "approve") => {
            memory_maintenance::execute_to(
                memory_maintenance::MaintenanceCommand::Apply { dir, id, expect },
                &mut out,
            )?;
            return Ok(json!({"id":id,"status":"applied"}));
        }
        ("memory", "reject") => {
            memory_maintenance::execute_to(
                memory_maintenance::MaintenanceCommand::Reject { dir, id, expect },
                &mut out,
            )?;
            return Ok(json!({"id":id,"status":"rejected"}));
        }
        _ => return Err("Action de décision inconnue.".into()),
    }
    Ok(serde_json::from_slice(&out)?)
}
fn decisions(state: &Dashboard, roster: &Roster) -> Result<Value> {
    let mut rows = Vec::new();
    for id in roster.bots.keys() {
        match roster.bot_dir(id) {
            Ok(dir) => {
                let mut row = task_decisions::decision_rows(vec![dir], state.db.as_deref())?;
                if let Some(arr) = row.as_array_mut() {
                    for entry in arr {
                        if let Some(obj) = entry.as_object_mut() {
                            obj.remove("dir");
                            obj.insert("bot".into(), json!(id));
                        }
                        rows.push(entry.clone());
                    }
                }
            }
            Err(e) => rows.push(json!({"bot":id,"error":e.to_string()})),
        }
    }
    Ok(json!({"decisions":rows}))
}
fn presentation(state: &Dashboard, body: &[u8]) -> Result<Value> {
    let val: Value = decode(body)?;
    let obj = val.as_object().ok_or("Objet JSON attendu.")?;
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "kind" | "id" | "folder" | "favorite"))
        || obj.contains_key("folder") == obj.contains_key("favorite")
    {
        return Err("Une seule modification de présentation est attendue.".into());
    }
    let kind = val["kind"]
        .as_str()
        .filter(|s| matches!(*s, "bot" | "group"))
        .ok_or("Type invalide.")?;
    let id = val["id"].as_str().ok_or("ID requis.")?;
    id_valid(id)?;
    if let Some(folder) = obj.get("folder") {
        let name = if folder.is_null() {
            None
        } else {
            Some(folder.as_str().ok_or("Nom de dossier invalide.")?)
        };
        organization::set_folder(&state.file, kind, id, name)?;
    } else {
        organization::set_favorite(
            &state.file,
            kind,
            id,
            val["favorite"].as_bool().ok_or("Favori booléen requis.")?,
        )?;
    }
    Ok(json!({"status":"updated"}))
}
fn dispatch(
    state: &Dashboard,
    method: &Method,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> Result<Value> {
    let roster = Roster::load(&state.file)?;
    let segments = path.split('/').collect::<Vec<_>>();
    if query.is_some()
        && !(method == Method::GET
            && (path == "/api/search" || matches!(segments.as_slice(), ["", "api", "bot", _])))
    {
        return Err("Paramètres inattendus.".into());
    }
    if method == Method::GET {
        return match segments.as_slice() {
            ["", "api", "roster"] => roster_summary(state, &roster),
            ["", "api", "bot", id] => {
                id_valid(id)?;
                let selected = if let Some(query) = query {
                    let q = url::form_urlencoded::parse(query.as_bytes()).collect::<Vec<_>>();
                    if q.len() != 1 || q[0].0 != "item" {
                        return Err("Paramètre de tâche invalide.".into());
                    }
                    Some(
                        q[0].1
                            .parse::<i64>()
                            .ok()
                            .filter(|n| *n > 0)
                            .ok_or("Numéro de tâche invalide.")?,
                    )
                } else {
                    None
                };
                bot_details(state, &roster, id, selected)
            }
            ["", "api", "group", id] => {
                id_valid(id)?;
                group::history(&state.file, id)
            }
            ["", "api", "decisions"] => decisions(state, &roster),
            ["", "api", "search"] => {
                let q =
                    url::form_urlencoded::parse(query.unwrap_or("").as_bytes()).collect::<Vec<_>>();
                if q.len() != 1 || q[0].0 != "q" || q[0].1.len() > 512 {
                    return Err("Paramètre de recherche invalide.".into());
                }
                Ok(serde_json::to_value(organization::search(
                    &roster,
                    &q[0].1,
                    state.db.as_deref(),
                )?)?)
            }
            _ => Err("Route inconnue.".into()),
        };
    }
    match segments.as_slice() {
        ["", "api", "bot", id, "send"] => {
            id_valid(id)?;
            send(state, &roster, id, decode(body)?)
        }
        ["", "api", "bot", id, "drain"] => {
            id_valid(id)?;
            let v: Value = decode(body)?;
            if v != json!({}) {
                return Err("Objet vide attendu.".into());
            }
            drain(state, &roster, id)
        }
        ["", "api", "bot", id, "new-thread"] => {
            id_valid(id)?;
            let data: Name = decode(body)?;
            let dir = roster.bot_dir(id)?;
            let _queue = chat_queue::lock(&dir)?;
            let _lock = super::run_lock(&dir)?;
            load_config(&dir)?;
            chat::create_thread_locked(&dir, &data.name)?;
            Ok(json!({"name":data.name}))
        }
        ["", "api", "group", "create"] => {
            let data: GroupCreate = decode(body)?;
            group::create(&state.file, &data.id, data.members)
        }
        ["", "api", "group", id, "send"] => {
            id_valid(id)?;
            let data: GroupSend = decode(body)?;
            group::send(
                &state.file,
                id,
                data.recipients,
                data.prompt,
                data.request_id,
                state.db.as_deref(),
            )
        }
        ["", "api", "group", id, "retry"] => {
            id_valid(id)?;
            let data: Retry = decode(body)?;
            group::retry(&state.file, id, data.request_id)
        }
        ["", "api", "decisions", "preview"] => preview(state, &roster, decode(body)?),
        ["", "api", "decisions", "resolve"] => resolve(state, &roster, decode(body)?),
        ["", "api", "roster", "presentation"] => presentation(state, body),
        _ => Err("Route inconnue.".into()),
    }
}
