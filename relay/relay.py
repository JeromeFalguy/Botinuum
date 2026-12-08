#!/usr/bin/env python3
"""Relais local GitHub/GitLab. Pas de dépendance Python externe."""
import argparse
import base64
from contextlib import closing
from dataclasses import dataclass
import fcntl
import hmac
from hashlib import sha256
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
import sys
import tempfile
import time
from urllib.parse import urlsplit

MAX_BODY = 2 * 1024 * 1024
MAX_PENDING = 1000
MAX_ATTEMPTS = 5
NAME = re.compile(r"[A-Za-z0-9_-]{1,60}\Z")
PART = re.compile(r"[A-Za-z0-9_.-]{1,120}\Z")
ACTIONS = {
    "github": {"opened", "reopened", "ready_for_review", "review_requested", "synchronize", "closed"},
    "gitlab": {"open", "reopen", "update", "close", "merge", "approval", "unapproval", "approved", "unapproved"},
}


class RequestError(Exception):
    def __init__(self, status):
        self.status = status


@dataclass(frozen=True)
class Route:
    name: str
    provider: str
    instance: str
    repository: str
    actions: tuple
    bot_dir: str
    trigger: str
    auth: str
    secret: bytes
    bot_db: str | None = None
    reviewer_id: int | None = None


def url(value):
    if not isinstance(value, str) or any(c.isspace() or ord(c) < 32 for c in value):
        raise ValueError("URL invalide")
    parsed = urlsplit(value)
    if (parsed.scheme not in ("http", "https") or not parsed.hostname
            or parsed.username or parsed.password or parsed.query or parsed.fragment):
        raise ValueError("URL invalide")
    if parsed.port == 0:
        raise ValueError("Port invalide")
    port = parsed.port or (443 if parsed.scheme == "https" else 80)
    return (parsed.scheme, parsed.hostname, port), parsed.path.rstrip("/")


def absolute(value, label):
    path = Path(value)
    if not path.is_absolute():
        raise ValueError(f"{label} doit être un chemin absolu")
    return str(path)


def load_config(path, server):
    doc = json.loads(path.read_text(encoding="utf-8"))
    routes = {}
    secret_envs = set()
    for name, cfg in doc["routes"].items():
        if not NAME.fullmatch(name) or not NAME.fullmatch(cfg["trigger"]):
            raise ValueError("Nom de route ou de déclencheur invalide")
        provider = cfg["provider"]
        auth = cfg["auth"]
        if auth not in {"github": ["github-hmac"], "gitlab": ["gitlab-signing", "gitlab-token"]}[provider]:
            raise ValueError("Authentification incompatible avec le fournisseur")
        parts = cfg["repository"].split("/")
        if (len(parts) < 2 or (provider == "github" and len(parts) != 2)
                or any(not PART.fullmatch(p) or p in (".", "..") for p in parts)):
            raise ValueError("Chemin de dépôt invalide")
        if not isinstance(cfg["actions"], list) or not cfg["actions"] or not set(cfg["actions"]) <= ACTIONS[provider]:
            raise ValueError("Action non prise en charge")
        url(cfg["instance"])
        reviewer = cfg.get("reviewerId")
        if reviewer is not None:
            allowed = {"github": {"review_requested"}, "gitlab": {"open", "update"}}[provider]
            if type(reviewer) is not int or reviewer < 1 or not set(cfg["actions"]) <= allowed:
                raise ValueError("reviewerId exige un ID numérique et des actions d’attribution compatibles")
        secret_envs.add(cfg["secretEnv"])
        secret = b""
        if server:
            value = os.environ.get(cfg["secretEnv"], "")
            if not value:
                raise ValueError(f"Secret manquant pour la route {name}")
            if auth == "gitlab-signing":
                if not value.startswith("whsec_"):
                    raise ValueError("Le secret GitLab signé doit commencer par whsec_")
                secret = base64.b64decode(value[6:], validate=True)
                if len(secret) < 32:
                    raise ValueError("Clé GitLab trop courte")
            else:
                secret = value.encode()
        routes[name] = Route(name, provider, cfg["instance"], cfg["repository"], tuple(cfg["actions"]),
                             absolute(cfg["botDir"], "botDir"), cfg["trigger"], auth, secret,
                             absolute(cfg["botDb"], "botDb") if cfg.get("botDb") else None,
                             reviewer)
    if not routes:
        raise ValueError("Aucune route configurée")
    return Path(absolute(doc["spool"], "spool")), absolute(doc["botinuum"], "botinuum"), routes, secret_envs


def authenticate(route, h, body):
    if route.auth == "github-hmac":
        signature = hmac.new(route.secret, body, sha256).hexdigest()
        if not hmac.compare_digest(("sha256=" + signature).encode(), h.get("x-hub-signature-256", "").encode()):
            raise RequestError(401)
        delivery = h.get("x-github-delivery")
        # GitHub's signature covers the body, not the delivery header.
        # Dedup by signed content so changing an unsigned header cannot replay it.
        if not delivery:
            raise RequestError(400)
        return signature
    if route.auth == "gitlab-token":
        if not hmac.compare_digest(route.secret, h.get("x-gitlab-token", "").encode()):
            raise RequestError(401)
        return (h.get("idempotency-key") or h.get("webhook-id") or h.get("x-gitlab-event-uuid")
                or sha256(body).hexdigest())
    delivery = h.get("webhook-id", "")
    stamp = h.get("webhook-timestamp", "")
    if not delivery or not stamp.isascii() or not stamp.isdecimal() or len(stamp) > 12:
        raise RequestError(401)
    if abs(time.time() - int(stamp)) > 300:
        raise RequestError(401)
    digest = hmac.digest(route.secret, f"{delivery}.{stamp}.".encode() + body, "sha256")
    expected = b"v1," + base64.b64encode(digest)
    if not any(hmac.compare_digest(expected, part.encode()) for part in h.get("webhook-signature", "").split()):
        raise RequestError(401)
    return delivery


def reviewer_matches(route, doc, action):
    target = route.reviewer_id
    if target is None:
        return True

    def ids(values):
        if not isinstance(values, list):
            return set()
        return {v for v in (x.get("id") if isinstance(x, dict) else x for x in values)
                if type(v) is int}

    if route.provider == "github":
        return action == "review_requested" and target in ids([doc.get("requested_reviewer")])
    if action == "open":
        return target in ids(doc.get("reviewers")) or target in ids(
            doc["object_attributes"].get("reviewer_ids"))
    changes = doc.get("changes") or {}
    change = changes.get("reviewer_ids") or changes.get("reviewers") or {}
    return target in (ids(change.get("current")) - ids(change.get("previous")))


def accept(route, headers, body):
    # Return only the allowed metadata, never titles, comments, body or credentials.
    h = {key.lower(): value for key, value in headers.items()}
    delivery = authenticate(route, h, body)
    if route.provider == "github" and h.get("x-github-event") != "pull_request":
        return None
    if route.provider == "gitlab" and h.get("x-gitlab-event") != "Merge Request Hook":
        return None
    try:
        doc = json.loads(body)
        if route.provider == "github":
            repo, action, pr = doc["repository"]["full_name"], doc["action"], doc["pull_request"]
            number, supplied_url, suffix = pr["number"], pr["html_url"], "/pull/"
        else:
            if doc["object_kind"] != "merge_request":
                return None
            repo, pr = doc["project"]["path_with_namespace"], doc["object_attributes"]
            action, number, supplied_url, suffix = pr["action"], pr["iid"], pr["url"], "/-/merge_requests/"
        if not isinstance(repo, str) or not isinstance(action, str) or type(number) is not int or number < 1:
            raise ValueError("Événement invalide")
        # Always compare the configured origin and exact project resource path.
        origin, prefix = url(route.instance)
        event_origin, event_path = url(supplied_url)
        matches_reviewer = reviewer_matches(route, doc, action)
    except (KeyError, ValueError, TypeError, AttributeError) as err:
        raise RequestError(400) from err
    if repo.casefold() != route.repository.casefold() or action not in route.actions or not matches_reviewer:
        return None
    expected_path = f"{prefix}/{route.repository}{suffix}{number}"
    # GitHub's owner/repo path is case-insensitive; preserve GitLab's path checks.
    paths_match = (event_path.casefold() == expected_path.casefold() if route.provider == "github"
                   else event_path == expected_path)
    if origin != event_origin or not paths_match:
        return None
    data = {"provider":route.provider, "repository":route.repository, "action":action,
            "number":number, "url":f"{route.instance.rstrip('/')}/{route.repository}{suffix}{number}"}
    return "webhook-" + sha256(f"{route.name}:{delivery}".encode()).hexdigest(), data


def connect(db):
    conn = sqlite3.connect(db, timeout=2)
    conn.row_factory = sqlite3.Row
    return conn


def init_db(db):
    db.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with closing(connect(db)) as conn, conn:
        conn.execute("""CREATE TABLE IF NOT EXISTS queue(
            event_id TEXT PRIMARY KEY, route TEXT NOT NULL, data TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending', attempts INTEGER NOT NULL DEFAULT 0,
            due INTEGER NOT NULL DEFAULT 0, queued INTEGER NOT NULL DEFAULT (CAST(strftime('%s','now') AS INTEGER)))""")
        conn.execute("CREATE INDEX IF NOT EXISTS queue_due ON queue(status, due, queued)")


def enqueue(db, route, key, data):
    with closing(connect(db)) as conn, conn:
        conn.execute("BEGIN IMMEDIATE")
        if conn.execute("SELECT 1 FROM queue WHERE event_id=?", (key,)).fetchone():
            return False
        if conn.execute("SELECT count(*) FROM queue WHERE status='pending'").fetchone()[0] >= MAX_PENDING:
            raise RequestError(503)
        conn.execute("INSERT INTO queue(event_id,route,data) VALUES(?,?,?)",
                     (key, route, json.dumps(data, ensure_ascii=False)))
        return True


def stats(db):
    with closing(connect(db)) as conn:
        return dict(conn.execute("SELECT status,count(*) FROM queue GROUP BY status"))


def wake(binary, route, row, spool, secret_envs):
    # Only the operator's config can set the command, bot directory or trigger.
    env = {k:v for k,v in os.environ.items() if k not in secret_envs}
    with tempfile.NamedTemporaryFile(dir=spool.parent, mode="w", encoding="utf-8") as data:
        data.write(row["data"])
        data.flush()
        args = [binary]
        if route.bot_db:
            args += ["--db", route.bot_db]
        args += ["bot", "wake", "--dir", route.bot_dir, "--trigger", route.trigger,
                 "--event-id", row["event_id"], "--event-data", data.name, "--json"]
        with subprocess.Popen(args, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.DEVNULL, start_new_session=True) as proc:
            try:
                return proc.wait(timeout=900) == 0
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                return False


def drain(db, routes, binary, secret_envs=(), now=None):
    """One wake per call; the filesystem lock allows only one worker per spool."""
    with open(str(db)+".worker.lock", "a", encoding="ascii") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return False
        with closing(connect(db)) as conn:
            clock = time.time() if now is None else now
            row = conn.execute("""SELECT * FROM queue WHERE status='pending' AND due <= ?
                              ORDER BY due,queued,event_id LIMIT 1""", (clock,)).fetchone()
            if row is None:
                return False
            route = routes.get(row["route"])
            try:
                okay = route is not None and wake(binary, route, row, db, secret_envs)
            except OSError:
                okay = False
            attempts = row["attempts"] + 1
            status = "done" if okay else "failed" if attempts >= MAX_ATTEMPTS else "pending"
            with conn:
                conn.execute("UPDATE queue SET status=?, attempts=?, due=? WHERE event_id=?",
                             (status, attempts, int(time.time() if now is None else now)
                              + 30*2**(attempts-1), row["event_id"]))
            print(json.dumps({"route":row["route"],"event_id":row["event_id"],"status":status,
                              "attempts":attempts}), flush=True)
            return True


class Server(HTTPServer):
    def __init__(self, port, db, routes):
        super().__init__(("127.0.0.1", port), Handler)
        self.db = db
        self.routes = routes

    def get_request(self):
        client, addr = super().get_request()
        client.settimeout(4)
        return client, addr


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass  # Do not log request content or untrusted header values.

    def reply(self, status, code):
        payload = json.dumps({"status":code}).encode()
        self.send_response(status)
        self.send_header("Content-Type","application/json")
        self.send_header("Content-Length",str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_POST(self):
        route = self.server.routes.get(self.path.removeprefix("/hooks/")) if self.path.startswith("/hooks/") else None
        if route is None:
            self.reply(404,"unknown_route")
            return
        try:
            lengths = self.headers.get_all("Content-Length", [])
            if len(lengths) != 1 or self.headers.get("Transfer-Encoding") is not None:
                raise RequestError(411)
            if not lengths[0].isascii() or not lengths[0].isdecimal() or len(lengths[0]) > 12:
                raise RequestError(400)
            length = int(lengths[0])
            if not 0 < length <= MAX_BODY:
                raise RequestError(413)
            if self.headers.get_content_type() != "application/json":
                raise RequestError(415)
            body = self.rfile.read(length)
            if len(body) != length:
                raise RequestError(400)
            result = accept(route, self.headers, body)
            if result is None:
                self.reply(200,"ignored")
            else:
                key, data = result
                new = enqueue(self.server.db, route.name, key, data)
                self.reply(202 if new else 200, "queued" if new else "duplicate")
        except RequestError as err:
            self.reply(err.status, "rejected")
        except sqlite3.Error:
            self.reply(503, "queue_unavailable")
        except (ConnectionError, TimeoutError):
            return


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", type=Path, required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    listen = commands.add_parser("serve")
    listen.add_argument("--port", type=int, default=8484)
    worker = commands.add_parser("worker")
    worker.add_argument("--watch", action="store_true")
    commands.add_parser("status")
    args = parser.parse_args()
    os.umask(0o077)
    try:
        db, binary, routes, secret_envs = load_config(args.config, args.command == "serve")
        init_db(db)
        if args.command == "serve":
            with Server(args.port, db, routes) as server:
                print(f"Relais sur 127.0.0.1:{server.server_port}", flush=True)
                server.serve_forever()
        elif args.command == "worker":
            while True:
                busy = drain(db, routes, binary, secret_envs)
                if not args.watch:
                    break
                if not busy:
                    time.sleep(2)
        else:
            print(json.dumps(stats(db)))
    except KeyboardInterrupt:
        return
    except (ValueError, KeyError, TypeError, OSError, sqlite3.Error) as err:
        parser.exit(1, f"Relais : {err}\n")


if __name__ == "__main__":
    main()
