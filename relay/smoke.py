"""Test local HTTP -> file SQLite -> CLI Rust -> faux Claude.
Usage : python3 relay/smoke.py target/debug/botinuum [--github-pr fichier.json]
Le fichier optionnel est la réponse réelle REST de la PR ; la livraison reste locale.
"""
import argparse
import hashlib
import hmac
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit

import relay

FAKE_CLAUDE = r'''#!/bin/sh
set -eu
if [ "$1" = "--version" ]; then echo "2.1.258 (Claude Code)"; exit 0; fi
cat >> "$SMOKE_OBSERVED"
printf '\n' >> "$SMOKE_OBSERVED"
printf '{"type":"result","is_error":false,"session_id":"%s","result":"Simulation"}\n' "$9"
'''


def verify(binary, gh, root):
    fixture = root / "claude"
    fixture.write_text(FAKE_CLAUDE, encoding="utf-8")
    fixture.chmod(0o700)
    observed = root / "observed"
    os.environ["SMOKE_OBSERVED"] = str(observed)
    os.environ["PATH"] = str(root) + ":" + os.environ.get("PATH", "")
    bot = root / "bot"
    subprocess.run([binary, "bot", "init", "--agent", "claude", "--id", "revue", "--dir", bot], check=True)
    (bot / "bot.json").write_text(json.dumps({
        "id":"revue", "agent":"claude", "triggers":{
            "review":{"type":"event","prompt":"Confirme la réception des métadonnées."}
        }}), encoding="utf-8")
    gh_url = urlsplit(gh["html_url"])
    origin = f"{gh_url.scheme}://{gh_url.netloc}"
    repo = gh["base"]["repo"]["full_name"]
    queue = root / "relay" / "queue.sqlite"
    config = root / "relay.json"
    config.write_text(json.dumps({
        "spool": str(queue), "botinuum": str(binary), "routes": {
            "gh": {
                "provider":"github", "instance":origin, "repository":repo, "actions":["opened"],
                "botDir":str(bot), "trigger":"review", "auth":"github-hmac", "secretEnv":"SMOKE_GITHUB_SECRET",
            },
            "gl": {
                "provider":"gitlab", "instance":"https://git.example.test/git",
                "repository":"team/sub/project", "actions":["open"], "botDir":str(bot),
                "trigger":"review", "auth":"gitlab-token", "secretEnv":"SMOKE_GITLAB_SECRET",
            },
        },
    }), encoding="utf-8")
    cli = [sys.executable, Path(relay.__file__), "--config", config]
    env = dict(os.environ, SMOKE_GITHUB_SECRET="fixture", SMOKE_GITLAB_SECRET="fixture")
    with subprocess.Popen([*cli, "serve", "--port", "0"], env=env, stdout=subprocess.PIPE,
                          text=True) as server:
        line = server.stdout.readline()
        assert line.startswith("Relais sur 127.0.0.1:"), line
        port = int(line.rsplit(":",1)[1])
        def post(path, headers, body):
            conn = HTTPConnection("127.0.0.1", port, timeout=5)
            conn.request("POST", path, body, {"Content-Type":"application/json", **headers})
            res = conn.getresponse()
            result = res.status, json.loads(res.read())["status"]
            conn.close()
            return result
        try:
            body = json.dumps({"action":"opened","repository":{"full_name":repo},
                               "pull_request":{"number":gh["number"],"html_url":gh["html_url"],"title":"pas dans le prompt"}}).encode()
            hs = {"X-GitHub-Event":"pull_request","X-GitHub-Delivery":"example"}
            assert post("/hooks/gh",hs,body) == (401,"rejected")
            hs["X-Hub-Signature-256"] = "sha256="+hmac.new(b"fixture",body,hashlib.sha256).hexdigest()
            assert post("/hooks/gh",hs,body) == (202,"queued")
            assert post("/hooks/gh",{**hs,"X-GitHub-Delivery":"redelivered"},body) == (200,"duplicate")
            gl_url = "https://git.example.test/git/team/sub/project/-/merge_requests/11"
            gl = json.dumps({"project":{"path_with_namespace":"team/sub/project"},
                             "object_kind":"merge_request",
                             "object_attributes":{"action":"open","iid":11,"url":gl_url}}).encode()
            glh = {"X-Gitlab-Event":"Merge Request Hook","X-Gitlab-Token":"fixture","Idempotency-Key":"gl-11"}
            assert post("/hooks/gl",glh,gl) == (202,"queued")
        finally:
            server.terminate()
            server.wait(timeout=5)
    # Process after HTTP shutdown to verify queue persistence.
    assert relay.stats(queue) == {"pending":2}
    for _ in range(3):
        subprocess.run([*cli,"worker"], check=True, timeout=10)
    result = subprocess.check_output([*cli,"status"], text=True, timeout=5)
    assert json.loads(result) == {"done":2}
    assert relay.stats(queue) == {"done":2}
    text = observed.read_text(encoding="utf-8")
    assert gh["html_url"] in text and gl_url in text and "pas dans le prompt" not in text
    runs = [json.loads(p.read_text()) for p in (bot / "runs").glob("*.json")]
    assert len(runs) == 2 and {r["mode"] for r in runs} == {"start","resume"}
    assert len({r["session_id"] for r in runs}) == 1
    assert all(r["status"] == "succeeded" for r in runs)
    print("Deux réveils vérifiés, même session, aucune facturation et GitHub dupliqué ignoré.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary",type=Path)
    parser.add_argument("--github-pr",type=Path)
    args = parser.parse_args()
    default = {"number":7,"html_url":"https://git.example.test/Team/Repo/pull/7",
               "base":{"repo":{"full_name":"Team/Repo"}}}
    gh = json.loads(args.github_pr.read_text()) if args.github_pr else default
    with tempfile.TemporaryDirectory(prefix="botinuum-relay-smoke-") as root:
        verify(args.binary.resolve(), gh, Path(root))


if __name__ == "__main__":
    main()
