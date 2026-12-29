use crate::{
    clean,
    store::{self, NewItem, Result},
    validate_url, visible,
};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};
use tempfile::NamedTempFile;

const SERVER: &str = "botinuum_todo";
const TOOLS: [&str; 6] = ["add", "list", "show", "note", "done", "reopen"];
const MAX_FRAME: u64 = 512 * 1024;
const PROTOCOLS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub(super) fn claude_config(
    dir: &Path,
    db: &Path,
    bot: &str,
    mut config: Value,
    thread: &str,
) -> Result<NamedTempFile> {
    let servers = config
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or("La configuration MCP du bot doit contenir un objet mcpServers.")?;
    if servers.contains_key(SERVER) {
        return Err("Le serveur MCP botinuum_todo est réservé au lanceur.".into());
    }
    let (command, args) = server_command(dir, db, bot, thread)?;
    servers.insert(
        SERVER.into(),
        json!({
            "type":"stdio", "command":command, "args":args
        }),
    );
    let mut f = NamedTempFile::new()?;
    serde_json::to_writer(f.as_file_mut(), &config)?;
    f.flush()?;
    Ok(f)
}

pub(super) fn server_command(
    dir: &Path,
    db: &Path,
    bot: &str,
    thread: &str,
) -> Result<(String, Vec<String>)> {
    let executable = std::env::current_exe()?
        .into_os_string()
        .into_string()
        .map_err(|_| "Le chemin de Botinuum doit être en UTF-8.")?;
    let db = db
        .to_str()
        .ok_or("Le chemin de la todo doit être en UTF-8.")?;
    Ok((
        executable,
        vec![
            "--db".into(),
            db.into(),
            "--bot".into(),
            bot.into(),
            "todo-mcp".into(),
            "--dir".into(),
            dir.to_str()
                .ok_or("Le dossier du bot doit être en UTF-8.")?
                .into(),
            "--thread".into(),
            thread.into(),
        ],
    ))
}

pub(super) fn permissions() -> String {
    format!(
        "{},mcp__{SERVER}__propose_automation,mcp__{SERVER}__ask_task,mcp__{SERVER}__wait_external,mcp__{SERVER}__resolve_external,mcp__{SERVER}__prepare_worktree",
        TOOLS.map(|tool| format!("mcp__{SERVER}__{tool}")).join(",")
    )
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({"name":name,"description":description,"inputSchema":{
        "type":"object","properties":properties,"required":required,"additionalProperties":false
    }})
}

fn tools(proposals: bool, tasks: bool) -> Value {
    let id = json!({"id":{"type":"integer","minimum":1}});
    let mut tools = vec![
        tool(
            "add",
            "Crée un item dans la todo du bot, sans doublon si la clé existe.",
            json!({
                "key":{"type":"string","maxLength":300},"title":{"type":"string","maxLength":240},
                "url":{"type":"string","maxLength":2048},"priority":{"type":"integer"}
            }),
            &["key", "title"],
        ),
        tool(
            "list",
            "Liste jusqu’à 100 items du bot pour l’état demandé.",
            json!({
                "state":{"type":"string","enum":["todo","done","all"]}
            }),
            &[],
        ),
        tool("show", "Lit un item de ce bot.", id.clone(), &["id"]),
        tool(
            "note",
            "Ajoute ou remplace la note d’un item ouvert. Fournis le texte, pas un chemin.",
            json!({
                "id":{"type":"integer","minimum":1},"text":{"type":"string","maxLength":65536}
            }),
            &["id", "text"],
        ),
        tool(
            "done",
            "Marque un item du bot comme terminé.",
            id.clone(),
            &["id"],
        ),
        tool(
            "reopen",
            "Remet un item du bot dans la liste ouverte.",
            id,
            &["id"],
        ),
    ];
    if proposals {
        tools.push(tool(
            "propose_automation",
            "Propose un nouveau déclencheur à faire confirmer par le propriétaire. Aucun enregistrement de règle ni lancement. Présente la proposition/UUID à l'utilisateur.",
            super::automation_proposals::schema(),
            &["name","trigger"],
        ));
    }
    if tasks {
        let properties = json!({"id":{"type":"integer","minimum":1},"text":{"type":"string","maxLength":8192},"context":{"type":"string","maxLength":32768}});
        tools.push(tool("ask_task","Enregistre une question pour le propriétaire sur un item ; contexte et fil d'origine permettent de reprendre. N'affirme pas avoir reçu une réponse.",properties.clone(),&["id","text"]));
        tools.push(tool(
            "wait_external",
            "Signale une attente d'événement externe distincte d'une question humaine.",
            properties,
            &["id", "text"],
        ));
        tools.push(tool("resolve_external","Lève uniquement une attente externe du fil d'origine, lorsque l'événement a été vérifié.",json!({"id":{"type":"string"}}),&["id"]));
    }
    if proposals {
        tools.push(tool("prepare_worktree", "Prépare ou retrouve un worktree isolé pour un item de code. Choisis uniquement un alias de dépôt autorisé. Un prompt optionnel délègue le travail au fil natif distinct après ce tour (une délégation initiale par item). Présente le chemin et le fil à l’utilisateur.", super::task_worktree::schema(), &["item","repo"]));
    }
    json!({"tools":tools})
}

fn call(
    db_path: &Path,
    bot: &str,
    dir: Option<&Path>,
    thread: Option<&str>,
    params: &Value,
) -> Result<Value> {
    let name = params["name"].as_str().ok_or("Nom d’outil manquant.")?;
    if matches!(name, "ask_task" | "wait_external" | "resolve_external") {
        let dir = dir.ok_or("Cet outil nécessite une session Botinuum.")?;
        let thread = thread.ok_or("Cet outil nécessite un fil Botinuum.")?;
        let args = params
            .get("arguments")
            .ok_or("Arguments de tâche manquants.")?;
        return if name == "resolve_external" {
            super::task_decisions::scoped_resume(dir, db_path, bot, thread, args)
        } else {
            super::task_decisions::scoped_wait(
                dir,
                db_path,
                bot,
                thread,
                args,
                if name == "ask_task" {
                    "question"
                } else {
                    "external"
                },
            )
        };
    }
    if name == "prepare_worktree" {
        let dir = dir.ok_or("Cet outil nécessite une session Botinuum.")?;
        let args = params
            .get("arguments")
            .ok_or("Arguments de worktree absents.")?;
        return super::task_worktree::prepare_mcp(dir, db_path, bot, args);
    }
    if name == "propose_automation" {
        let dir = dir.ok_or("Cet outil nécessite une session Botinuum.")?;
        let args = params
            .get("arguments")
            .ok_or("Arguments de proposition manquants.")?;
        return super::automation_proposals::propose(dir, bot, thread, args);
    }
    let allowed: &[&str] = match name {
        "add" => &["key", "title", "url", "priority"],
        "list" => &["state"],
        "show" | "done" | "reopen" => &["id"],
        "note" => &["id", "text"],
        _ => return Err("Outil inconnu.".into()),
    };
    let default_args = json!({});
    let args = params.get("arguments").unwrap_or(&default_args);
    let obj = args
        .as_object()
        .ok_or("Les arguments doivent former un objet.")?;
    if obj.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err("Argument inconnu : le bot et la base sont fixés par le lanceur.".into());
    }
    let string = |k: &str| {
        args[k]
            .as_str()
            .ok_or_else(|| format!("{k} doit être une chaîne."))
    };
    let id = || {
        args["id"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("ID d’item invalide.")
    };
    let mut db = store::open(db_path)?;
    Ok(match name {
        "add" => {
            let key = clean(string("key")?, 300);
            let title = clean(string("title")?, 240);
            if key.is_empty() || title.is_empty() {
                return Err("Une clé et un titre non vides sont nécessaires.".into());
            }
            let url = if obj.contains_key("url") {
                string("url")?
            } else {
                ""
            };
            validate_url(url)?;
            let priority = if obj.contains_key("priority") {
                args["priority"].as_i64().ok_or("Priorité invalide.")?
            } else {
                0
            };
            serde_json::to_value(store::add(
                &mut db,
                bot,
                NewItem {
                    key: &key,
                    title: &title,
                    url,
                    priority,
                    notes: "",
                },
            )?)?
        }
        "list" => {
            let filter = match if obj.contains_key("state") {
                string("state")?
            } else {
                "todo"
            } {
                "todo" => Some("todo"),
                "done" => Some("done"),
                "all" => None,
                _ => return Err("État invalide (todo, done ou all).".into()),
            };
            serde_json::to_value(store::list_limited(&db, bot, filter, 100)?)?
        }
        "show" => serde_json::to_value(store::get(&db, bot, id()?)?)?,
        "note" => {
            let note = string("text")?;
            if note.len() > 65_536 {
                return Err("La note dépasse 64 Kio.".into());
            }
            serde_json::to_value(store::note(&db, bot, id()?, &visible(note))?)?
        }
        "done" | "reopen" => serde_json::to_value(store::transition(
            &mut db,
            bot,
            id()?,
            if name == "done" { "done" } else { "todo" },
        )?)?,
        _ => unreachable!(),
    })
}

pub(crate) fn serve(db: &Path, bot: &str, dir: Option<&Path>, thread: Option<&str>) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut frame = Vec::new();
    loop {
        frame.clear();
        if (&mut input)
            .take(MAX_FRAME + 1)
            .read_until(b'\n', &mut frame)?
            == 0
        {
            return Ok(());
        }
        if frame.len() as u64 > MAX_FRAME {
            return Err("Message MCP trop volumineux.".into());
        }
        let request: Value = match serde_json::from_slice(&frame) {
            Ok(request) => request,
            Err(_) => {
                writeln!(out, "{}", rpc_error(&Value::Null, -32700, "Invalid JSON"))?;
                out.flush()?;
                continue;
            }
        };
        let Some(id) = request.get("id") else {
            continue;
        };
        let params = &request["params"];
        let result = if request["jsonrpc"] != "2.0" {
            rpc_error(id, -32600, "Invalid JSON-RPC request")
        } else {
            let result = match request["method"].as_str() {
                Some("initialize") => {
                    let version = params["protocolVersion"]
                        .as_str()
                        .filter(|v| PROTOCOLS.contains(v))
                        .unwrap_or(PROTOCOLS[0]);
                    json!({"protocolVersion":version,"capabilities":{"tools":{}},"serverInfo":{"name":SERVER,"version":env!("CARGO_PKG_VERSION")}})
                }
                Some("ping") => json!({}),
                Some("tools/list") => tools(dir.is_some(), dir.is_some() && thread.is_some()),
                Some("tools/call") => {
                    let (is_error, text) = match call(db, bot, dir, thread, params) {
                        Ok(data) => (false, data.to_string()),
                        Err(e) => (true, e.to_string()),
                    };
                    json!({"isError":is_error,"content":[{"type":"text","text":text}]})
                }
                _ => {
                    writeln!(out, "{}", rpc_error(id, -32601, "Method not found"))?;
                    out.flush()?;
                    continue;
                }
            };
            json!({"jsonrpc":"2.0","id":id,"result":result})
        };
        writeln!(out, "{result}")?;
        out.flush()?;
    }
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
