"""Real Claude client: reviewed task handoff to another bot's existing thread.

Uses a loopback model double and two disposable dedicated profiles, never real
credentials. CI passes --protect-control to exercise both actual Landlock guards.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--claude", type=Path, default=shutil.which("claude"))
    parser.add_argument("--protect-control", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    claude = Path(args.claude).resolve(strict=True)
    bodies = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"{}")

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            if not self.path.startswith("/v1/messages"):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"{}")
                return
            bodies.append(body)
            message = {
                "id": f"msg_transfer_{len(bodies)}", "type": "message", "role": "assistant",
                "model": body.get("model", "claude-opus-5-5"), "content": [],
                "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 20, "output_tokens": 0},
            }
            if body.get("stream"):
                events = [
                    {"type": "message_start", "message": message},
                    {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
                    {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "LOCAL-TRANSFER-ACK"}},
                    {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": 5}},
                    {"type": "message_stop"},
                ]
                data = "".join(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n" for event in events).encode()
                content_type = "text/event-stream"
            else:
                message.update(content=[{"type": "text", "text": "LOCAL-TRANSFER-ACK"}], stop_reason="end_turn")
                data = json.dumps(message).encode()
                content_type = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_):
            pass

    with tempfile.TemporaryDirectory(prefix="botinuum-transfer-") as temp, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            root = Path(temp)
            home = root / "home"
            home.mkdir()
            bindir = root / "bin"
            bindir.mkdir()
            (bindir / "claude").symlink_to(claude)
            env = {"PATH": f"{bindir}{os.pathsep}{os.environ['PATH']}", "HOME": str(home), "LANG": "C.UTF-8", "TERM": "xterm-256color", "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1"}
            api_env = {"ANTHROPIC_API_KEY": "fixture-key", "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}", "DISABLE_TELEMETRY": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1", "ENABLE_TOOL_SEARCH": "false", "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1"}

            def run(db, *cmd):
                result = subprocess.run([binary, "--db", db, *map(str, cmd)], env=env, capture_output=True, text=True, timeout=60)
                assert result.returncode == 0, (cmd, result.stdout, result.stderr)
                if args.protect_control and cmd[:2] == ("bot", "run"):
                    assert "Landlock" in result.stderr, result.stderr
                return result.stdout

            def setup(name):
                bot = root / name
                work = bot / "work" if args.protect_control else bot
                db = work / "items.sqlite"
                run(db, "bot", "init", "--id", name, "--dir", bot, "--profile", "dedicated", "--protect-control" if args.protect_control else "--no-protect-control")
                cfg = bot / "profile" / ".claude"
                (cfg / "settings.json").write_text(json.dumps({"env": api_env}))
                initial = {"hasCompletedOnboarding": True, "numStartups": 10, "theme": "dark", "projects": {str(work): {"hasTrustDialogAccepted": True, "allowedTools": [], "hasCompletedProjectOnboarding": True}}, "customApiKeyResponses": {"approved": ["fixture-key"], "rejected": []}}
                for path in (bot / "profile" / ".claude.json", cfg / ".claude.json"):
                    path.write_text(json.dumps(initial))
                (bot / "SOUL.md").write_text(f"MISSION-{name}")
                return bot, work, db

            source, source_work, src_db = setup("source")
            target, _, dst_db = setup("target")
            (source_work / "MEMORY.md").write_text("SOURCE-PRIVATE-MEMORY-SENTINEL")
            run(src_db, "bot", "run", "--dir", source, "--prompt", "SOURCE-PRIVATE-CHAT-SENTINEL")
            run(dst_db, "bot", "chat", "new", "--dir", target, "--name", "review")
            run(dst_db, "bot", "run", "--dir", target, "--thread", "review", "--prompt", "TARGET-EXISTING-CHAT-SENTINEL")
            previous = json.loads((target / "chats/review/state.json").read_text())["session_id"]
            new = json.loads(run(src_db, "--bot", "source", "add", "--title", "Review the changes", "--key", "review", "--json"))
            handoff = root / "handoff.md"
            handoff.write_text("OWNER-REVIEWED-HANDOFF-SENTINEL")
            common = ("--dir", source, "--to", target, "--destination-db", dst_db, "--thread", "review", "--item", new["id"], "--handoff-file", handoff)
            count = len(bodies)
            preview = json.loads(run(src_db, "bot", "transfer", "preview", *common))
            assert len(bodies) == count
            accepted = json.loads(run(src_db, "bot", "transfer", "apply", *common, "--expect", preview["revision"]))
            assert accepted["phase"] == "accepted"
            assert len(bodies) > count
            assert json.loads((target / "chats/review/state.json").read_text())["session_id"] == previous
            assert not (target / "state.json").exists()
            transfer_calls = [json.dumps(b) for b in bodies[count:]]
            assert any(all(marker in b for marker in ("OWNER-REVIEWED-HANDOFF-SENTINEL", "TARGET-EXISTING-CHAT-SENTINEL", "MISSION-target")) for b in transfer_calls), transfer_calls
            assert all("SOURCE-PRIVATE-CHAT-SENTINEL" not in b and "SOURCE-PRIVATE-MEMORY-SENTINEL" not in b for b in transfer_calls)
            records = json.loads(run(dst_db, "bot", "chat", "queue", "--dir", target, "--json"))
            assert len(records) == 1 and records[0]["id"] == accepted["id"] and records[0]["status"] == "succeeded", records
            before = len(bodies)
            run(src_db, "bot", "transfer", "resume", "--dir", source, "--id", accepted["id"])
            assert len(bodies) == before
            print("Actual Claude task transfer -> existing target session; private source context not exposed; idempotent wake. Loopback only.")
        finally:
            server.shutdown()


if __name__ == "__main__":
    main()
