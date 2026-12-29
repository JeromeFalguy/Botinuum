"""Real Claude/Codex clients, one protected bot, loopback model doubles only.

The initial Claude turn and both returns are headless; the first Codex turn
uses the real terminal UI. No model is called by switch-engine itself. Use
the same pinned engines as native CI (Claude Code 2.1.353, Codex CLI 0.149.0).

    python3 tests/engine_switch_smoke.py target/debug/botinuum
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

from codex_interactive_smoke import wait_for_native_turn


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    claude_bodies = []
    codex_bodies = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            if self.path.startswith("/v1/messages"):
                claude_bodies.append(body)
                message = {
                    "id": f"msg_test_{len(claude_bodies)}", "type": "message",
                    "role": "assistant", "model": body.get("model", "claude-opus-5-5"),
                    "content": [], "stop_reason": None, "stop_sequence": None,
                    "usage": {"input_tokens": 20, "output_tokens": 0},
                }
                if body.get("stream"):
                    events = [
                        {"type": "message_start", "message": message},
                        {"type": "content_block_start", "index": 0,
                         "content_block": {"type": "text", "text": ""}},
                        {"type": "content_block_delta", "index": 0,
                         "delta": {"type": "text_delta", "text": "CLAUDE-LOCAL-ANSWER"}},
                        {"type": "content_block_stop", "index": 0},
                        {"type": "message_delta", "delta": {
                            "stop_reason": "end_turn", "stop_sequence": None},
                         "usage": {"output_tokens": 3}},
                        {"type": "message_stop"},
                    ]
                    data = "".join(
                        f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
                        for event in events
                    ).encode()
                    self.reply(data, "text/event-stream")
                else:
                    message.update(
                        content=[{"type": "text", "text": "CLAUDE-LOCAL-ANSWER"}],
                        stop_reason="end_turn",
                    )
                    self.reply(json.dumps(message).encode(), "application/json")
                return

            if self.path == "/v1/responses":
                codex_bodies.append(body)
                n = len(codex_bodies)
                item = {
                    "id": f"msg_{n}", "type": "message", "role": "assistant",
                    "status": "completed", "phase": "final_answer",
                    "content": [{"type": "output_text", "text": f"LOCAL_TEST_{n}", "annotations": []}],
                }
                events = (
                    {"type": "response.output_item.added", "item": {**item, "content": []}},
                    {"type": "response.output_item.done", "item": item},
                    {"type": "response.completed", "response": {
                        "id": f"resp_{n}", "status": "completed",
                        "usage": {"input_tokens": 20, "output_tokens": 5, "total_tokens": 25}}},
                )
                data = "".join(f"data: {json.dumps(event)}\n\n" for event in events).encode()
                self.reply(data, "text/event-stream")
                return

            # Claude may make non-model setup requests. No external service.
            self.reply(b"{}", "application/json")

        def reply(self, body, content_type):
            self.send_response(200)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix=".botinuum-switch-smoke-", dir=Path.cwd()) as temp:
                root = Path(temp).resolve()
                bot = root / "bot"
                work = bot / "work"
                env = {
                    "PATH": os.environ["PATH"], "HOME": str(root),
                    "LANG": "C.UTF-8", "TERM": "xterm-256color",
                    "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1",
                }
                def cli(*args):
                    return subprocess.check_output(
                        [binary, "bot", *args, "--dir", bot], env=env, timeout=60, text=True,
                    )

                cli("init", "--id", "switch", "--agent", "claude", "--profile", "dedicated")
                profile = bot / "profile"
                claude = profile / ".claude"
                stub_url = f"http://127.0.0.1:{server.server_port}"
                settings_env = {
                    "ANTHROPIC_API_KEY": "fake-key", "ANTHROPIC_BASE_URL": stub_url,
                    "DISABLE_TELEMETRY": "1", "DISABLE_NONESSENTIAL_TRAFFIC": "1",
                    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1",
                    "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1",
                }
                (claude / "settings.json").write_text(json.dumps({"env": settings_env}))
                initial_settings = {
                    "hasCompletedOnboarding": True, "numStartups": 10, "theme": "dark",
                    "projects": {str(work): {
                        "hasTrustDialogAccepted": True, "allowedTools": [],
                        "hasCompletedProjectOnboarding": True,
                    }},
                    "customApiKeyResponses": {"approved": ["fake-key"], "rejected": []},
                }
                for path in (profile / ".claude.json", claude / ".claude.json"):
                    path.write_text(json.dumps(initial_settings))
                config = json.loads((bot / "bot.json").read_text())
                config["systemPromptMode"] = "replace"
                (bot / "bot.json").write_text(json.dumps(config))
                (bot / "SOUL.md").write_text("SWITCH-SHARED-MISSION")
                (work / "MEMORY.md").write_text("SWITCH-SHARED-MEMORY")

                def active_id():
                    return json.loads(cli("status", "--json"))["session_id"]

                def switch(to, source, summary):
                    handoff = root / "handoff.json"
                    handoff.write_text(json.dumps({"main": summary}))
                    before = (len(claude_bodies), len(codex_bodies))
                    preview = json.loads(cli("switch-engine", "--to", to, "--handoff-file", handoff))
                    assert preview["status"] == "preview"
                    assert preview["missingHandoffs"] == []
                    assert preview["switch"]["threads"]["main"]["summary"] == summary
                    applied = json.loads(cli("switch-engine", "--to", to, "--handoff-file", handoff,
                                             "--apply", "--expect", source, "--expect-revision", preview["revision"]))
                    assert applied["status"] == "applied"
                    assert (len(claude_bodies), len(codex_bodies)) == before

                cli("run", "--prompt", "CLAUDE-FIRST-SWITCH-SENTINEL")
                claude_id = active_id()
                assert claude_id
                transcript = list((claude / "projects").glob(f"*/{claude_id}.jsonl"))
                assert len(transcript) == 1
                switch("codex", "claude", "CLAUDE-TO-CODEX-REVIEWED-HANDOFF")

                codex = profile / ".codex"
                (codex / "config.toml").write_text(f'''model_provider = "mock"
model = "gpt-5.3-codex"
check_for_update_on_startup = false
disable_paste_burst = true
[analytics]
enabled = false
[model_providers.mock]
name = "Botinuum local model double"
base_url = "{stub_url}/v1"
wire_api = "responses"
[projects.{json.dumps(str(bot))}]
trust_level = "trusted"
[projects.{json.dumps(str(work))}]
trust_level = "trusted"
''')
                wait_for_native_turn(binary, bot, env, "CODEX-FIRST-SWITCH-SENTINEL",
                                     "LOCAL_TEST_1", codex_bodies)
                codex_id = active_id()
                assert codex_id and codex_id != claude_id
                first_codex = json.dumps(codex_bodies[-1], ensure_ascii=False)
                assert "CLAUDE-TO-CODEX-REVIEWED-HANDOFF" in first_codex
                assert "SWITCH-SHARED-MISSION" in first_codex
                assert "SWITCH-SHARED-MEMORY" in first_codex
                assert "CLAUDE-FIRST-SWITCH-SENTINEL" not in first_codex

                switch("claude", "codex", "CODEX-TO-CLAUDE-REVIEWED-HANDOFF")
                assert active_id() == claude_id
                cli("run", "--prompt", "CLAUDE-RETURN-SWITCH-SENTINEL")
                assert active_id() == claude_id
                assert list((claude / "projects").glob(f"*/{claude_id}.jsonl")) == transcript
                resumed_claude = [json.dumps(b, ensure_ascii=False) for b in claude_bodies
                                  if "CLAUDE-RETURN-SWITCH-SENTINEL" in json.dumps(b)]
                assert any("CLAUDE-FIRST-SWITCH-SENTINEL" in b and
                           "CODEX-TO-CLAUDE-REVIEWED-HANDOFF" in b for b in resumed_claude)

                switch("codex", "claude", "CLAUDE-SECOND-TO-CODEX-REVIEWED-HANDOFF")
                assert active_id() == codex_id
                cli("run", "--prompt", "CODEX-RETURN-SWITCH-SENTINEL")
                assert active_id() == codex_id
                last_codex = json.dumps(codex_bodies[-1], ensure_ascii=False)
                assert "CODEX-FIRST-SWITCH-SENTINEL" in last_codex
                assert "CLAUDE-SECOND-TO-CODEX-REVIEWED-HANDOFF" in last_codex
                refs = json.loads(cli("chat", "list", "--json"))[0]["engine_sessions"]
                assert refs == {"claude": claude_id, "codex": codex_id}
                print("Protected Claude→Codex native→Claude→Codex round trip preserved both IDs and reviewed handoffs.")
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
