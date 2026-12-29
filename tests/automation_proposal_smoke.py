"""Actual native Claude Code proposal in a disposable profile with local model double.

No real account, APIs or inherited configuration; protected mode requires Linux Landlock.
    python tests/automation_proposal_smoke.py target/debug/botinuum --protect-control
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
import time

import pexpect


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--claude", type=Path, default=shutil.which("claude"))
    parser.add_argument("--protect-control", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not args.claude:
        parser.error("Claude Code not found")
    claude = Path(args.claude).resolve(strict=True)
    target = "mcp__botinuum_todo__propose_automation"
    state = {"calls": 0, "sent": False, "result_seen": False}

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b"{}")

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            if not self.path.startswith("/v1/messages"):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b"{}")
                return

            state["calls"] += 1
            names = [tool.get("name", "") for tool in body.get("tools", [])]
            messages = body.get("messages", [])
            # Native tool results must explicitly refer to this simulated call.
            for message in messages:
                content = message.get("content")
                if not isinstance(content, list):
                    continue
                for item in content:
                    if (
                        item.get("type") == "tool_result"
                        and item.get("tool_use_id") == "toolu_automation"
                        and not item.get("is_error")
                        and "pending_confirmation" in json.dumps(item.get("content"))
                    ):
                        state["result_seen"] = True

            if (
                target in names
                and not state["sent"]
                and "PROPOSE-SMOKE-SENTINEL" in json.dumps(messages)
            ):
                state["sent"] = True
                content = {
                    "type": "tool_use", "id": "toolu_automation", "name": target,
                    "input": {
                        "name": "morning",
                        "trigger": {
                            "type": "schedule",
                            "prompt": "Prepare the priority review.",
                            "schedule": {"cron": "0 9 * * 1-5", "timezone": "UTC"},
                            "thread": {"type": "main"},
                        },
                    },
                }
                stop = "tool_use"
            else:
                content = {
                    "type": "text",
                    "text": "LOCAL-PROPOSAL-READY" if state["result_seen"] else "NO-PROPOSAL-YET",
                }
                stop = "end_turn"
            reply = {
                "type": "message", "id": f"msg_proposal_{state['calls']}",
                "role": "assistant", "model": body["model"],
                "usage": {"input_tokens": 20, "output_tokens": 10},
                "stop_reason": stop, "stop_sequence": None, "content": [content],
            }
            self.send_response(200)
            if body.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                events = [
                    {"type": "message_start", "message": {**reply, "content": [], "stop_reason": None}},
                ]
                if content["type"] == "text":
                    events.extend([
                        {"type": "content_block_start", "index": 0,
                         "content_block": {"type": "text", "text": ""}},
                        {"type": "content_block_delta", "index": 0,
                         "delta": {"type": "text_delta", "text": content["text"]}},
                    ])
                else:
                    events.append({"type": "content_block_start", "index": 0, "content_block": content})
                events.extend([
                    {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None},
                     "usage": {"output_tokens": 10}},
                    {"type": "message_stop"},
                ])
                for event in events:
                    self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
                    self.wfile.flush()
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(reply).encode())

        def log_message(self, *_):
            pass

    with tempfile.TemporaryDirectory(prefix="botinuum-automation-proposal-") as tmp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                root = Path(tmp)
                home = root / "home"
                home.mkdir()
                bin_dir = root / "bin"
                bin_dir.mkdir()
                (bin_dir / "claude").symlink_to(claude)
                bot = root / "bot"
                env = {
                    "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
                    "HOME": str(home), "TERM": "xterm-256color", "LANG": "C.UTF-8",
                    "NO_PROXY": "localhost,127.0.0.1",
                    "no_proxy": "localhost,127.0.0.1",
                    "ENABLE_TOOL_SEARCH": "false",
                }
                subprocess.run([
                    binary, "bot", "init", "--agent", "claude", "--id", "proposal",
                    "--dir", bot, "--profile", "dedicated",
                    "--protect-control" if args.protect_control else "--no-protect-control",
                ], env=env, check=True, timeout=15)

                work = bot / "work" if args.protect_control else bot
                config_home = bot / "profile"
                cfg = config_home / ".claude"
                settings_env = {
                    "ANTHROPIC_API_KEY": "fixture-only-key",
                    "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                    "DISABLE_TELEMETRY": "1",
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                    "DISABLE_NONESSENTIAL_TRAFFIC": "1",
                    "DISABLE_AUTOUPDATER": "1",
                    "ENABLE_TOOL_SEARCH": "false",
                    "NO_PROXY": "localhost,127.0.0.1",
                    "no_proxy": "localhost,127.0.0.1",
                }
                (cfg / "settings.json").write_text(json.dumps({"env": settings_env}), encoding="utf-8")
                initial_settings = {
                    "hasCompletedOnboarding": True, "numStartups": 10, "theme": "dark",
                    "projects": {str(work): {
                        "hasTrustDialogAccepted": True,
                        "allowedTools": [],
                        "hasCompletedProjectOnboarding": True,
                    }},
                    "customApiKeyResponses": {"approved": ["fixture-only-key"], "rejected": []},
                }
                for path in (config_home / ".claude.json", cfg / ".claude.json"):
                    path.write_text(json.dumps(initial_settings), encoding="utf-8")
                config = bot / "bot.json"
                before = config.read_bytes()

                child = pexpect.spawn(
                    str(binary), ["bot", "chat", "open", "--dir", str(bot)],
                    env=env, cwd=str(work), encoding="utf-8", timeout=45,
                    dimensions=(36, 120),
                )
                try:
                    child.expect("❯")
                    time.sleep(2)
                    child.send("PROPOSE-SMOKE-SENTINEL")
                    time.sleep(0.5)
                    child.send("\r")
                    child.expect("LOCAL-PROPOSAL-READY")
                    assert state["sent"] and state["result_seen"], state
                    assert config.read_bytes() == before, "Chat must not register the trigger"
                    time.sleep(2)
                    child.send("/exit")
                    time.sleep(0.5)
                    child.send("\r")
                    child.expect(pexpect.EOF)
                except (pexpect.TIMEOUT, pexpect.EOF) as exc:
                    raise AssertionError(f"Native proposal tool response not observed: {child.before[-3000:]}") from exc
                finally:
                    child.close(force=True)
                assert child.exitstatus == 0, (child.exitstatus, child.signalstatus)
                assert config.read_bytes() == before

                def owner(action, *extra):
                    return json.loads(subprocess.check_output([
                        binary, "bot", "automation-proposal", action, "--dir", bot, *extra,
                    ], env=env, timeout=15))

                pending = owner("list")
                assert len(pending) == 1 and pending[0]["name"] == "morning", pending
                draft_id = pending[0]["id"]
                draft = owner("preview", "--id", draft_id)
                assert draft["trigger"]["prompt"] == "Prepare the priority review."
                assert draft["trigger"]["schedule"] == {"cron": "0 9 * * 1-5", "timezone": "UTC"}
                assert owner("apply", "--id", draft_id, "--expect", draft["revision"])["status"] == "registered"
                assert json.loads(config.read_text())["triggers"]["morning"] == draft["trigger"]
                print("Actual native Claude proposal -> exact owner preview -> confirmed automation, all loopback.")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
