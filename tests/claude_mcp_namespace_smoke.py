"""A real shared Claude Code must not reuse approvals for replaced MCP identities.

Only a fresh HOME, loopback model double and two temporary SQLite todos.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve(strict=True)
    state = {"phase": "old", "called": False, "native_name": None, "seen": set(), "requests": 0}

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"{}")

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers["content-length"])))
            if not self.path.startswith("/v1/messages"):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"{}")
                return
            state["requests"] += 1
            names = [tool.get("name", "") for tool in data.get("tools", [])]
            state["seen"].update(names)
            common = next((name for name in names if name.startswith("mcp__btu_inventory_")
                           and name.endswith("__add")), None)
            target = "mcp__inventory__add" if state["phase"] == "old" else common
            if target and target in names and not state["called"]:
                state["called"] = True
                state["native_name"] = target
                content = {"type": "tool_use", "id": "toolu_" + state["phase"],
                           "name": target, "input": {"key": state["phase"], "title": "Local approval test"}}
                stop = "tool_use"
            else:
                content = {"type": "text", "text": "DONE"}
                stop = "end_turn"
            reply = {"type": "message", "id": f"msg_{state['requests']}", "role": "assistant",
                     "model": data["model"], "usage": {"input_tokens": 20, "output_tokens": 10},
                     "stop_reason": stop, "stop_sequence": None, "content": [content]}
            self.send_response(200)
            if data.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                events = [
                    {"type": "message_start", "message": {**reply, "content": [], "stop_reason": None}},
                    {"type": "content_block_start", "index": 0, "content_block": content},
                    {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": None},
                     "usage": {"output_tokens": 10}},
                    {"type": "message_stop"},
                ]
                for event in events:
                    self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
                    self.wfile.flush()
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps(reply).encode())

        def log_message(self, *_):
            pass

    with tempfile.TemporaryDirectory(prefix="botinuum-claude-namespace-") as tmp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                root = Path(tmp)
                home = root / "home"
                config_dir = home / ".claude"
                config_dir.mkdir(parents=True)
                bot = root / "bot"
                env = {"PATH": os.environ["PATH"], "HOME": str(home), "CLAUDE_CONFIG_DIR": str(config_dir),
                       "LANG": "C.UTF-8", "TERM": "xterm-256color",
                       "ANTHROPIC_API_KEY": "fixture-only-key",
                       "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                       "ENABLE_TOOL_SEARCH": "false", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                       "DISABLE_AUTOUPDATER": "1", "DISABLE_TELEMETRY": "1"}
                subprocess.run([binary, "bot", "init", "--dir", bot, "--id", "probe"], env=env, check=True)
                old_db, new_db = root / "old.sqlite", root / "new.sqlite"

                def mcp(db):
                    return {"command": str(binary), "args": ["--db", str(db), "--bot", "inventory", "todo-mcp"]}

                native_config = {"hasCompletedOnboarding": True, "numStartups": 10,
                                 "projects": {str(bot): {"hasTrustDialogAccepted": True,
                                                         "hasCompletedProjectOnboarding": True}},
                                 "mcpServers": {"inventory": mcp(old_db)}}
                for path in (home / ".claude.json", config_dir / ".claude.json"):
                    path.write_text(json.dumps(native_config))
                (config_dir / "settings.json").write_text(json.dumps({"permissions": {"allow": ["mcp__inventory__add"]}}))
                config = bot / "bot.json"
                value = json.loads(config.read_text())
                value["mcpServers"] = {"inventory": mcp(new_db)}
                config.write_text(json.dumps(value))

                def items(db):
                    if not db.exists():
                        return set()
                    rows = json.loads(subprocess.check_output([binary, "--db", db, "--bot", "inventory",
                                                                "list", "--json"], env=env))
                    return {row["item_key"] for row in rows}

                def run(phase):
                    state.update(phase=phase, called=False, native_name=None)
                    out = subprocess.run([binary, "bot", "run", "--dir", bot, "--prompt", f"Probe {phase}"],
                                         env=env, text=True, capture_output=True, timeout=45)
                    assert out.returncode == 0, (out.stdout, out.stderr)
                    assert state["called"], (phase, state["seen"])
                    return state["native_name"]

                assert run("old") == "mcp__inventory__add"
                assert items(old_db) == {"old"} and not items(new_db)
                denied_name = run("denied")
                assert denied_name != "mcp__inventory__add"
                assert items(old_db) == {"old"} and not items(new_db), "Prior approval leaked to new MCP identity"
                value["mcpServers"]["inventory"]["allowedTools"] = ["add"]
                config.write_text(json.dumps(value))
                allowed_name = run("allowed")
                assert allowed_name != denied_name
                assert items(new_db) == {"allowed"} and items(old_db) == {"old"}, "Explicit approval was not scoped"
                print("Claude shared: old tool approved, new common tool denied, explicitly approved identity works.")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
