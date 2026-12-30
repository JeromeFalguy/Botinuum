#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use uuid::Uuid;

// A harmless fake client, compatible with the native headless launcher's exact flags.
const ENGINE: &str = r#"#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
id=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print|--strict-mcp-config) shift ;;
    --resume|--session-id) id=$2; shift 2 ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    *) exit 99 ;;
  esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
prompt=$(cat)
printf '%s\n' "$prompt" >> calls
printf '{"type":"result","is_error":false,"session_id":"%s","result":"LOCAL-WEB-ACK"}\n' "$id"
"#;
struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    roster: PathBuf,
    db: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        fs::write(root.join("claude"), ENGINE).unwrap();
        fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let f = Self {
            roster: root.join("roster.json"),
            db: root.join("items.sqlite"),
            root,
            _tmp: tmp,
        };
        for id in ["alpha", "beta", "private"] {
            let dir = f.root.join(id);
            f.run(&["bot", "init", "--dir", dir.to_str().unwrap(), "--id", id]);
            fs::write(
                dir.join("SOUL.md"),
                if id == "private" {
                    "unregistered-secret-sentinel"
                } else {
                    "Revue de code"
                },
            )
            .unwrap();
            if id != "private" {
                f.run(&[
                    "bot",
                    "roster",
                    "--file",
                    f.roster.to_str().unwrap(),
                    "add",
                    "--dir",
                    dir.to_str().unwrap(),
                ]);
            }
        }
        f.run(&[
            "--bot",
            "alpha",
            "add",
            "--key",
            "review",
            "--title",
            "Relire le contrat",
            "--json",
        ]);
        f
    }
    fn command(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_botinuum"));
        let path = env::join_paths(
            std::iter::once(self.root.clone())
                .chain(env::split_paths(&env::var_os("PATH").unwrap())),
        )
        .unwrap();
        c.env("PATH", path)
            .env("HOME", &self.root)
            .env("CLAUDE_CONFIG_DIR", self.root.join(".claude"))
            .arg("--db")
            .arg(&self.db);
        c
    }
    fn run(&self, args: &[&str]) -> String {
        let o = self.command().args(args).output().unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap()
    }
    fn start(&self) -> Server {
        let mut child = self
            .command()
            .args([
                "bot",
                "web",
                "--file",
                self.roster.to_str().unwrap(),
                "--port",
                "0",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut address = String::new();
        let mut code = String::new();
        output.read_line(&mut address).unwrap();
        output.read_line(&mut code).unwrap();
        let port = address
            .trim()
            .rsplit(':')
            .next()
            .unwrap()
            .parse()
            .expect("web port");
        let token = code.trim().rsplit(' ').next().unwrap().to_owned();
        assert_eq!(token.len(), 64);
        Server {
            child,
            port,
            token,
            _output: output,
        }
    }
    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }
}
struct Server {
    child: Child,
    port: u16,
    token: String,
    _output: BufReader<std::process::ChildStdout>,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
#[derive(Debug)]
struct Http {
    status: u16,
    headers: String,
    body: String,
}
impl Http {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).expect(&self.body)
    }
}
fn request(
    port: u16,
    host: &str,
    method: &str,
    path: &str,
    token: Option<&str>,
    origin: Option<&str>,
    body: Option<&Value>,
) -> Http {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let payload = body
        .map(|v| serde_json::to_string(v).unwrap())
        .unwrap_or_default();
    let mut headers = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
    if let Some(t) = token {
        headers += &format!("Authorization: Bearer {t}\r\n");
    }
    if let Some(o) = origin {
        headers += &format!("Origin: {o}\r\n");
    }
    if body.is_some() {
        headers += &format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        );
    }
    write!(stream, "{headers}\r\n{payload}").unwrap();
    let mut bytes = String::new();
    stream.read_to_string(&mut bytes).unwrap();
    let (header, body) = bytes.split_once("\r\n\r\n").unwrap();
    let status = header
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    Http {
        status,
        headers: header.to_owned(),
        body: body.to_owned(),
    }
}
impl Server {
    fn get(&self, path: &str) -> Http {
        request(
            self.port,
            &format!("127.0.0.1:{}", self.port),
            "GET",
            path,
            Some(&self.token),
            None,
            None,
        )
    }
    fn post(&self, path: &str, body: &Value) -> Http {
        let host = format!("127.0.0.1:{}", self.port);
        request(
            self.port,
            &host,
            "POST",
            path,
            Some(&self.token),
            Some(&format!("http://{host}")),
            Some(body),
        )
    }
    fn wait_queue(&self, path: &str, id: Uuid) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let result = self.get(path);
            assert_eq!(result.status, 200, "{result:?}");
            if let Some(row) = result.json()["queue"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["id"] == id.to_string() && r["status"] == "succeeded")
            {
                return row.clone();
            }
            assert!(Instant::now() < deadline, "queue timeout: {result:?}");
            thread::sleep(Duration::from_millis(40));
        }
    }
}
#[test]
fn authenticated_loopback_ui_and_roster_only() {
    let f = Fixture::new();
    let s = f.start();
    let host = format!("127.0.0.1:{}", s.port);
    let page = request(s.port, &host, "GET", "/", None, None, None);
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Botinuum"));
    assert!(page.headers.contains("content-security-policy:"));
    assert!(!page.body.contains(&s.token));
    for (h, o, t) in [(&host[..], None, None), (&host[..], None, Some("wrong"))] {
        assert_eq!(
            request(s.port, h, "GET", "/api/roster", t, o, None).status,
            401
        );
    }
    assert_eq!(
        request(
            s.port,
            "my-remote-host.invalid",
            "GET",
            "/api/roster",
            Some(&s.token),
            None,
            None
        )
        .status,
        403
    );
    assert_eq!(
        request(
            s.port,
            &host,
            "GET",
            "/api/roster?token=hello",
            None,
            None,
            None
        )
        .status,
        401
    );
    let bogus = json!({"thread":"main","prompt":"NO-CALL","request_id":Uuid::new_v4()});
    assert_eq!(
        request(
            s.port,
            &host,
            "POST",
            "/api/bot/alpha/send",
            None,
            None,
            Some(&bogus)
        )
        .status,
        401
    );
    assert_eq!(
        request(
            s.port,
            &host,
            "POST",
            "/api/bot/alpha/send",
            Some(&s.token),
            Some("http://other.invalid"),
            Some(&bogus)
        )
        .status,
        403
    );
    assert!(!f.dir("alpha").join("calls").exists());
    let list = s.get("/api/roster");
    assert_eq!(list.status, 200);
    assert_eq!(list.json()["bots"].as_array().unwrap().len(), 2);
    assert!(!list.body.contains("unregistered-secret-sentinel"));
    assert_eq!(s.get("/api/bot/private").status, 400);
    assert_eq!(s.get("/api/bot/%2e%2e").status, 400);
    assert_eq!(s.get("/api/search?q=contrat").json()["hits"][0]["item"], 1);
    assert_eq!(
        s.post(
            "/api/roster/presentation",
            &json!({"kind":"bot","id":"alpha","folder":"Travail"})
        )
        .status,
        200
    );
    assert_eq!(
        s.post(
            "/api/roster/presentation",
            &json!({"kind":"bot","id":"alpha","favorite":true})
        )
        .status,
        200
    );
    assert_eq!(s.get("/api/roster").json()["bots"][0]["folder"], "Travail");
    // Equivalent to an SSH local port forward: actual TCP proxy on a different
    // loopback port, browser Host/Origin refer to the local forwarded port.
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let forwarded = listener.local_addr().unwrap().port();
    let remote = s.port;
    let forward = thread::spawn(move || {
        let (mut local, _) = listener.accept().unwrap();
        let mut remote = TcpStream::connect(("127.0.0.1", remote)).unwrap();
        let mut local_read = local.try_clone().unwrap();
        let mut remote_write = remote.try_clone().unwrap();
        let outgoing = thread::spawn(move || {
            let _ = std::io::copy(&mut local_read, &mut remote_write);
            let _ = remote_write.shutdown(std::net::Shutdown::Write);
        });
        let _ = std::io::copy(&mut remote, &mut local);
        let _ = local.shutdown(std::net::Shutdown::Both);
        outgoing.join().unwrap();
    });
    let external_host = format!("localhost:{forwarded}");
    assert_eq!(
        request(
            forwarded,
            &external_host,
            "GET",
            "/api/roster",
            Some(&s.token),
            Some(&format!("http://{external_host}")),
            None
        )
        .status,
        200
    );
    forward.join().unwrap();
}
#[test]
fn sends_and_resolves_question_with_exact_revision_and_stable_id() {
    let f = Fixture::new();
    let s = f.start();
    assert_eq!(
        s.post("/api/bot/alpha/new-thread", &json!({"name":"review"}))
            .status,
        200
    );
    let id = Uuid::new_v4();
    let msg = json!({"thread":"review","prompt":"WEB-ONLY","request_id":id});
    assert_eq!(s.post("/api/bot/alpha/send", &msg).status, 200);
    assert_eq!(
        s.wait_queue("/api/bot/alpha", id)["details"],
        "LOCAL-WEB-ACK"
    );
    assert_eq!(s.post("/api/bot/alpha/send", &msg).status, 200);
    assert_eq!(s.wait_queue("/api/bot/alpha", id)["status"], "succeeded");
    assert_eq!(
        fs::read_to_string(f.dir("alpha").join("calls"))
            .unwrap()
            .lines()
            .filter(|s| *s == "WEB-ONLY")
            .count(),
        1
    );
    let item = serde_json::from_str::<Value>(&f.run(&["--bot", "alpha", "list", "--json"]))
        .unwrap()[0]["id"]
        .as_i64()
        .unwrap()
        .to_string();
    let asked: Value = serde_json::from_str(&f.run(&[
        "bot",
        "task",
        "ask",
        "--dir",
        f.dir("alpha").to_str().unwrap(),
        "--item",
        &item,
        "--thread",
        "review",
        "--text",
        "Quel choix ?",
    ]))
    .unwrap();
    let qid = asked["id"].as_str().unwrap();
    let decisions = s.get("/api/decisions").json();
    assert_eq!(decisions["decisions"][0]["questions"][0]["id"], qid);
    let preview = s.post(
        "/api/decisions/preview",
        &json!({"bot":"alpha","type":"question","id":qid}),
    );
    assert_eq!(preview.status, 200, "{preview:?}");
    let rev = preview.json()["revision"].as_str().unwrap().to_owned();
    let rejected=s.post("/api/decisions/resolve",&json!({"bot":"alpha","type":"question","id":qid,"expect":"0".repeat(64),"action":"approve","answer":"NON-APPROVED"}));
    assert_eq!(rejected.status, 400);
    let approved=s.post("/api/decisions/resolve",&json!({"bot":"alpha","type":"question","id":qid,"expect":rev,"action":"approve","answer":"Option A"}));
    assert_eq!(approved.status, 200, "{approved:?}");
    let answered = s.wait_queue("/api/bot/alpha", Uuid::parse_str(qid).unwrap());
    assert_eq!(answered["thread"], "review");
    assert!(answered["prompt"].as_str().unwrap().contains("Option A"));
    assert_eq!(
        s.get("/api/bot/alpha").json()["threads"][1]["name"],
        "review"
    );
    assert!(!f.dir("private").join("calls").exists());
}

#[test]
fn partial_search_includes_exact_selected_task_outside_page() {
    let f = Fixture::new();
    for n in 0..105 {
        f.run(&[
            "--bot",
            "alpha",
            "add",
            "--key",
            &format!("extra-{n}"),
            "--title",
            &format!("Tâche de remplissage {n}"),
            "--json",
        ]);
    }
    let target: Value = serde_json::from_str(&f.run(&[
        "--bot",
        "alpha",
        "add",
        "--key",
        "extra-selected",
        "--title",
        "Hors des cent tâches",
        "--json",
    ]))
    .unwrap();
    let id = target["id"].as_i64().unwrap();
    fs::rename(f.dir("beta"), f.root.join("beta-removed")).unwrap();
    let s = f.start();
    let search = s.get("/api/search?q=cent");
    assert_eq!(search.status, 200, "{search:?}");
    let data = search.json();
    assert_eq!(data["hits"][0]["item"], id);
    assert_eq!(data["warnings"][0]["bot"], "beta");
    assert!(
        !s.get("/api/bot/alpha").json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == id)
    );
    let opened = s.get(&format!("/api/bot/alpha?item={id}"));
    assert_eq!(opened.status, 200, "{opened:?}");
    assert_eq!(opened.json()["selected_item"], id);
    assert_eq!(opened.json()["items"][0]["id"], id);
    let missing = s.get("/api/bot/alpha?item=999999").json();
    assert!(missing["selected_item_error"].is_string());
    assert_eq!(s.get("/api/bot/alpha?item=1&item=2").status, 400);
}
