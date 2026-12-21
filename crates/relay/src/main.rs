mod queue;
mod webhook;

use axum::{
    Router,
    body::to_bytes,
    extract::{Path as RoutePath, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use clap::{Parser, Subcommand};
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use webhook::{Config, header};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const MAX_BODY: usize = 2 * 1024 * 1024;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[arg(long)]
    config: PathBuf,
    #[command(subcommand)]
    command: Mode,
}

#[derive(Subcommand)]
enum Mode {
    /// Reçoit les webhooks sur 127.0.0.1 uniquement.
    Serve {
        #[arg(long, default_value_t = 8484)]
        port: u16,
    },
    /// Traite un événement, ou surveille la file en continu.
    Worker {
        #[arg(long)]
        watch: bool,
    },
    /// Donne le nombre d’événements par état, en JSON.
    Status,
}

fn unix_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn run(cli: Cli) -> Result<()> {
    #[cfg(unix)]
    // SAFETY: called before creating runtime threads or opening spool files.
    unsafe {
        libc::umask(0o077);
    }
    let config = Config::load(&cli.config, matches!(cli.command, Mode::Serve { .. }))?;
    if matches!(cli.command, Mode::Serve { .. } | Mode::Worker { .. }) {
        config.warn_shared_routes();
    }
    queue::init(&config.spool)?;
    match cli.command {
        Mode::Serve { port } => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(serve(config, port)),
        Mode::Worker { watch } => {
            loop {
                let event = queue::drain(&config)?;
                if let Some(summary) = &event {
                    println!("{summary}");
                }
                if !watch {
                    break;
                }
                if event.is_none() {
                    std::thread::sleep(Duration::from_secs(2));
                }
            }
            Ok(())
        }
        Mode::Status => {
            println!("{}", serde_json::to_string(&queue::status(&config.spool)?)?);
            Ok(())
        }
    }
}

async fn serve(config: Config, port: u16) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let app = Router::new()
        .route("/hooks/{route}", post(handle))
        .with_state(Arc::new(config));
    println!("Relais sur {}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}

fn reply(status: StatusCode, code: &'static str) -> Response {
    (
        status,
        [("content-type", "application/json")],
        format!(r#"{{"status":"{code}"}}"#),
    )
        .into_response()
}

async fn handle(
    State(cfg): State<Arc<Config>>,
    RoutePath(name): RoutePath<String>,
    request: Request,
) -> Response {
    let Some(route) = cfg.routes.get(&name) else {
        return reply(StatusCode::NOT_FOUND, "unknown_route");
    };
    let (meta, body) = request.into_parts();
    let reject = |status| reply(status, "rejected");
    if meta.uri.query().is_some() {
        return reject(StatusCode::BAD_REQUEST);
    }
    if meta.headers.contains_key("transfer-encoding") {
        return reject(StatusCode::LENGTH_REQUIRED);
    }
    let Some(length) =
        header(&meta.headers, "content-length").and_then(|v| v.parse::<usize>().ok())
    else {
        return reject(StatusCode::LENGTH_REQUIRED);
    };
    if !(1..=MAX_BODY).contains(&length) {
        return reject(StatusCode::PAYLOAD_TOO_LARGE);
    }
    if !header(&meta.headers, "content-type")
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
    {
        return reject(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    let body = match tokio::time::timeout(Duration::from_secs(4), to_bytes(body, MAX_BODY)).await {
        Ok(Ok(bytes)) if bytes.len() == length => bytes,
        Ok(_) => return reject(StatusCode::BAD_REQUEST),
        Err(_) => return reject(StatusCode::REQUEST_TIMEOUT),
    };
    let (key, data) = match route.accept(&name, &meta.headers, &body) {
        Ok(Some(pair)) => pair,
        Ok(None) => return reply(StatusCode::OK, "ignored"),
        Err(status) => return reject(status),
    };
    let spool = cfg.spool.clone();
    match tokio::task::spawn_blocking(move || queue::enqueue(&spool, &name, &key, &data)).await {
        Ok(Ok(queue::Enqueue::New)) => reply(StatusCode::ACCEPTED, "queued"),
        Ok(Ok(queue::Enqueue::Duplicate)) => reply(StatusCode::OK, "duplicate"),
        Ok(Ok(queue::Enqueue::Full)) => reply(StatusCode::SERVICE_UNAVAILABLE, "queue_full"),
        _ => reply(StatusCode::SERVICE_UNAVAILABLE, "queue_unavailable"),
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("botinuum-relay : {e}");
            ExitCode::FAILURE
        }
    }
}
