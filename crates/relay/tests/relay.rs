#![cfg(unix)]
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn sign(key: &[u8], body: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(body);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn post(port: u16, path: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    write!(stream, "POST /hooks/{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len()).unwrap();
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n").unwrap();
    }
    write!(stream, "\r\n").unwrap();
    stream.write_all(body).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    let (header, content) = reply.split_once("\r\n\r\n").unwrap();
    (
        header
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap(),
        serde_json::from_str::<Value>(content).unwrap()["status"]
            .as_str()
            .unwrap()
            .into(),
    )
}

fn cli(config: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_botinuum-relay"));
    cmd.arg("--config").arg(config);
    cmd
}

#[test]
fn rust_relay_authenticates_routes_and_drains_durable_queue() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("relay.json");
    let fake_core = dir.path().join("botinuum");
    let seen = dir.path().join("observed");
    fs::write(&fake_core, r#"#!/bin/sh
set -eu
test -z "${RELAY_TEST_GH:-}${RELAY_TEST_GL:-}${RELAY_TEST_OLD:-}"
test "$1 $2" = "bot wake"
event=0
for arg in "$@"; do
  if [ "$event" -eq 1 ]; then cat "$arg" >> "$RELAY_TEST_SEEN"; printf '\n' >> "$RELAY_TEST_SEEN"; fi
  event=0
  if [ "$arg" = "--event-data" ]; then event=1; fi
done
if [ -n "${BOTINUUM_RELAY_E2E_CORE:-}" ]; then exec "$BOTINUUM_RELAY_E2E_CORE" "$@"; fi
"#).unwrap();
    fs::set_permissions(&fake_core, fs::Permissions::from_mode(0o700)).unwrap();
    let bot = dir.path().join("bot");
    let core = std::env::var_os("BOTINUUM_RELAY_E2E_CORE");
    if let Some(core) = &core {
        let local = Command::new(core)
            .args(["bot", "init", "--agent", "claude", "--id", "revue", "--dir"])
            .arg(&bot)
            .output()
            .unwrap();
        assert!(local.status.success(), "{local:?}");
        fs::write(bot.join("bot.json"), r#"{"id":"revue","agent":"claude","triggers":{"review":{"type":"event","prompt":"Confirme la réception."}}}"#).unwrap();
        let claude = dir.path().join("claude");
        fs::write(
            &claude,
            r#"#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then echo "2.1.258 (Claude Code)"; exit 0; fi
cat >/dev/null
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Simulation"}\n' "$9"
"#,
        )
        .unwrap();
        fs::set_permissions(claude, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(dir.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let spool = dir.path().join("queue");
    fs::write(&config, serde_json::to_vec(&json!({
        "spool": spool,
        "botinuum": fake_core,
        "routes": {
            "gh": {
                "provider":"github", "instance":"https://git.example.test:8443",
                "repository":"Team/Repo", "actions":["opened"], "auth":"github-hmac",
                "secretEnv":"RELAY_TEST_GH", "botDir":bot, "trigger":"review"
            },
            "gl": {
                "provider":"gitlab", "instance":"https://git.example.test/git",
                "repository":"group/sub/repo", "actions":["update"], "reviewerId":42,
                "auth":"gitlab-signing", "secretEnv":"RELAY_TEST_GL", "botDir":bot, "trigger":"review"
            },
            "issues-gh": {
                "provider":"github", "kind":"issue", "instance":"https://git.example.test:8443",
                "repository":"Team/Repo", "actions":["opened"], "auth":"github-hmac",
                "secretEnv":"RELAY_TEST_GH", "botDir":bot, "trigger":"review"
            },
            "issues-gl": {
                "provider":"gitlab", "kind":"issue", "instance":"https://git.example.test/git",
                "repository":"group/sub/repo", "actions":["update"], "assigneeId":42,
                "auth":"gitlab-signing", "secretEnv":"RELAY_TEST_GL", "botDir":bot, "trigger":"review"
            },
            "old": {
                "provider":"gitlab", "instance":"https://gitlab.com",
                "repository":"group/repo", "actions":["open"], "auth":"gitlab-token",
                "secretEnv":"RELAY_TEST_OLD", "botDir":bot, "trigger":"review"
            }
        }
    })).unwrap()).unwrap();
    let gl_key = [48u8; 32];
    let mut server = Server(
        cli(&config)
            .args(["serve", "--port", "0"])
            .env("RELAY_TEST_GH", "secret")
            .env(
                "RELAY_TEST_GL",
                format!("whsec_{}", STANDARD.encode(gl_key)),
            )
            .env("RELAY_TEST_OLD", "legacy")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut address = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut address)
        .unwrap();
    let port = address.trim().rsplit(':').next().unwrap().parse().unwrap();

    let body = br#"{"repository":{"full_name":"Team/Repo"},"action":"opened","pull_request":{"number":7,"html_url":"https://git.example.test:8443/Team/Repo/pull/7","title":"A NE PAS COPIER"}}"#;
    let sig = format!("sha256={}", hex(&sign(b"secret", body)));
    let common = [
        ("X-GitHub-Event", "pull_request"),
        ("X-GitHub-Delivery", "test"),
    ];
    assert_eq!(post(port, "gh", &common, body), (401, "rejected".into()));
    assert_eq!(
        post(
            port,
            "gh",
            &[common[0], common[1], ("X-Hub-Signature-256", &sig)],
            body
        ),
        (202, "queued".into())
    );
    assert_eq!(
        post(
            port,
            "gh",
            &[
                common[0],
                ("X-GitHub-Delivery", "different"),
                ("X-Hub-Signature-256", &sig)
            ],
            body
        ),
        (200, "duplicate".into())
    );

    let wrong = br#"{"repository":{"full_name":"Team/Repo"},"action":"opened","pull_request":{"number":7,"html_url":"https://external.example/Team/Repo/pull/7"}}"#;
    assert_eq!(
        post(
            port,
            "gh",
            &[common[0], common[1], ("X-Hub-Signature-256", &sig)],
            wrong
        ),
        (401, "rejected".into())
    );
    let wrong_sig = format!("sha256={}", hex(&sign(b"secret", wrong)));
    assert_eq!(
        post(
            port,
            "gh",
            &[common[0], common[1], ("X-Hub-Signature-256", &wrong_sig)],
            wrong
        ),
        (200, "ignored".into())
    );
    let body = br#"{"project":{"path_with_namespace":"group/sub/repo"},"object_kind":"merge_request","object_attributes":{"iid":8,"action":"update","url":"https://git.example.test/git/group/sub/repo/-/merge_requests/8"},"changes":{"reviewer_ids":{"previous":[],"current":[42]}}}"#;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let gitlab = |route: &str, event: &str, id: &str, now: u64, body: &[u8]| {
        let stamp = now.to_string();
        let mut signed = format!("{id}.{stamp}.").into_bytes();
        signed.extend(body);
        let sig = format!("v1,{}", STANDARD.encode(sign(&gl_key, &signed)));
        post(
            port,
            route,
            &[
                ("X-Gitlab-Event", event),
                ("webhook-id", id),
                ("webhook-timestamp", &stamp),
                ("webhook-signature", &sig),
            ],
            body,
        )
    };
    assert_eq!(
        gitlab("gl", "Merge Request Hook", "old", now - 600, body),
        (401, "rejected".into())
    );
    assert_eq!(
        gitlab("gl", "Merge Request Hook", "new", now, body),
        (202, "queued".into())
    );
    let unrelated = br#"{"project":{"path_with_namespace":"group/sub/repo"},"object_kind":"merge_request","object_attributes":{"iid":8,"action":"update","url":"https://git.example.test/git/group/sub/repo/-/merge_requests/8"},"changes":{"reviewer_ids":{"previous":[42],"current":[42,99]}}}"#;
    assert_eq!(
        gitlab("gl", "Merge Request Hook", "unrelated", now, unrelated),
        (200, "ignored".into())
    );
    let legacy = br#"{"project":{"path_with_namespace":"group/repo"},"object_kind":"merge_request","object_attributes":{"iid":9,"action":"open","url":"https://gitlab.com/group/repo/-/merge_requests/9"}}"#;
    assert_eq!(
        post(
            port,
            "old",
            &[
                ("X-Gitlab-Event", "Merge Request Hook"),
                ("X-Gitlab-Token", "legacy")
            ],
            legacy
        ),
        (202, "queued".into())
    );
    let opened = br#"{"repository":{"full_name":"Team/Repo"},"action":"opened","issue":{"number":19,"html_url":"https://git.example.test:8443/Team/Repo/issues/19","body":"A NE PAS COPIER"}}"#;
    let sig = format!("sha256={}", hex(&sign(b"secret", opened)));
    assert_eq!(
        post(
            port,
            "issues-gh",
            &[
                ("X-GitHub-Event", "issues"),
                common[1],
                ("X-Hub-Signature-256", &sig)
            ],
            opened
        ),
        (202, "queued".into())
    );
    assert_eq!(
        post(
            port,
            "gh",
            &[
                ("X-GitHub-Event", "issues"),
                common[1],
                ("X-Hub-Signature-256", &sig)
            ],
            opened
        ),
        (200, "ignored".into())
    );
    let assigned = br#"{"project":{"path_with_namespace":"group/sub/repo"},"object_kind":"issue","object_attributes":{"iid":22,"action":"update","url":"https://git.example.test/git/group/sub/repo/-/issues/22"},"changes":{"assignee_ids":{"previous":[],"current":[42]}}}"#;
    assert_eq!(
        gitlab("issues-gl", "Issue Hook", "issue", now, assigned),
        (202, "queued".into())
    );
    assert_eq!(
        gitlab("issues-gl", "Issue Hook", "issue", now, assigned),
        (200, "duplicate".into())
    );
    drop(server);
    let status = |expected| {
        let o = cli(&config).arg("status").output().unwrap();
        assert!(o.status.success(), "{:?}", o);
        assert_eq!(
            serde_json::from_slice::<Value>(&o.stdout).unwrap(),
            expected
        );
    };
    status(json!({"pending":5}));
    for _ in 0..5 {
        let o = cli(&config)
            .arg("worker")
            .env("RELAY_TEST_SEEN", &seen)
            .env("PATH", &path)
            .env("RELAY_TEST_GH", "dont-forward")
            .env("RELAY_TEST_GL", "dont-forward")
            .env("RELAY_TEST_OLD", "dont-forward")
            .output()
            .unwrap();
        assert!(o.status.success(), "{:?}", o);
        if core.is_some() {
            assert!(
                String::from_utf8_lossy(&o.stderr)
                    .contains("la route gh vise un bot en profil partagé")
            );
        }
    }
    status(json!({"done":5}));
    let payloads = fs::read_to_string(seen).unwrap();
    assert!(
        payloads.contains("pull/7")
            && payloads.contains("merge_requests/8")
            && payloads.contains("merge_requests/9")
            && payloads.contains("issues/19")
            && payloads.contains("issues/22")
    );
    assert!(!payloads.contains("A NE PAS COPIER"));
    if core.is_some() {
        let runs: Vec<Value> = fs::read_dir(bot.join("runs"))
            .unwrap()
            .map(|entry| serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap())
            .collect();
        assert_eq!(runs.len(), 5);
        assert!(
            runs.iter()
                .all(|run| run["session_id"] == runs[0]["session_id"]
                    && run["trigger"] == "event"
                    && run["status"] == "succeeded")
        );
    }
}
