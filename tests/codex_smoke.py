"""Smoke test with a real Codex CLI and a loopback Responses API double.

Usage: python3 tests/codex_smoke.py target/debug/botinuum
Uses a fresh Codex home, no ChatGPT credentials, and no paid calls.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

from mcp_smoke_fixture import add_bot_tools, assert_bot_tools


def smoke(binary, provider_url, requests, root, mode):
    home = root / "codex-home"
    home.mkdir(mode=0o700, parents=True)
    (home / "config.toml").write_text(
        f'''model_provider = "mock"
model = "gpt-5.3-codex"
[model_providers.mock]
name = "Botinuum local model double"
base_url = "{provider_url}"
wire_api = "responses"
''',
        encoding="utf-8",
    )
    local_home = root / "home"
    local_home.mkdir()
    env = {"PATH": os.environ["PATH"], "HOME": str(local_home), "CODEX_HOME": str(home),
           "LANG": "C.UTF-8", "TERM": "xterm-256color",
           "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1"}
    bot = root / "bot"
    subprocess.run(
        [binary, "bot", "init", "--agent", "codex", "--id", "smoke", "--dir", bot],
        env=env, check=True, timeout=15,
    )
    config_path = bot / "bot.json"
    cfg = json.loads(config_path.read_text(encoding="utf-8"))
    cfg.update(systemPromptMode=mode, triggers={
        "signal": {"type": "event", "prompt": "Quel mot avais-je demandé de retenir ?"}
    })
    config_path.write_text(json.dumps(cfg), encoding="utf-8")
    add_bot_tools(bot, binary, env)
    requests.clear()
    ids = []
    for mission, args in (
        ("PAPRIKA", ["run", "--prompt", "Retiens LUCIOLE"]),
        ("CUMIN", ["wake", "--trigger", "signal", "--event-id", "test-1"]),
    ):
        (bot / "SOUL.md").write_text(mission, encoding="utf-8")
        subprocess.run(
            [binary, "bot", *args, "--dir", bot, "--json"],
            env=env, check=True, timeout=30,
        )
        ids.append(json.loads((bot / "state.json").read_text())["session_id"])
    assert ids[0] == ids[1] and len(requests) == 2, (ids, len(requests))
    first, second = [json.dumps(b, ensure_ascii=False) for b in requests]
    assert_bot_tools([first, second], bot)
    assert all("mcp__inventory__" in body and "mcp__botinuum_todo__" in body for body in (first, second))
    assert "PAPRIKA" in first and "CUMIN" in second
    assert "LUCIOLE" in second and "Réponse locale 1" in second
    assert "Ce dossier est ton espace" in first and "items.sqlite" in second
    if mode == "replace":
        for body in requests:
            assert body["instructions"].startswith("# Botinuum"), body["instructions"][:100]
    print(f"{mode}: même session, historique et contexte actualisé")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve()
    requests = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            length = int(self.headers.get("Content-Length", "0"))
            requests.append(json.loads(self.rfile.read(length)))
            n = len(requests)
            item = {
                "id": f"msg_{n}", "type": "message", "role": "assistant", "status": "completed",
                "phase": "final_answer",
                "content": [{"type": "output_text", "text": f"Réponse locale {n}", "annotations": []}],
            }
            events = (
                {"type": "response.output_item.added", "item": {**item, "content": []}},
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {
                    "id": f"resp_{n}", "status": "completed",
                    "usage": {"input_tokens": 20, "output_tokens": 5, "total_tokens": 25},
                }},
            )
            data = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix=".botinuum-smoke-", dir=Path.cwd()) as temp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            for mode in ("append", "replace"):
                smoke(binary, f"http://127.0.0.1:{server.server_port}/v1", requests, Path(temp) / mode, mode)
            server.shutdown()


if __name__ == "__main__":
    main()
