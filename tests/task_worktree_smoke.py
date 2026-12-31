"""Native Claude worktree delegation smoke, local model double only.

    python tests/task_worktree_smoke.py target/debug/botinuum --protect-control

No real auth, model costs or inherited settings. Requires Claude 2.1.353,
pexpect, and Git. Protected mode requires a usable Linux Landlock ABI.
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
    state = {"calls": [], "sent": False, "result_seen": False}
    target = "mcp__botinuum_todo__prepare_worktree"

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
            state["calls"].append(body)
            messages = body.get("messages", [])
            serialized = json.dumps(messages)
            names = [tool.get("name", "") for tool in body.get("tools", [])]
            for message in messages:
                for content in message.get("content", []) if isinstance(message.get("content"), list) else []:
                    if (content.get("type") == "tool_result"
                            and content.get("tool_use_id") == "toolu_worktree"
                            and not content.get("is_error")
                            and "delegation_id" in json.dumps(content.get("content"))
                            and "task-wt-1" in json.dumps(content.get("content"))):
                        state["result_seen"] = True
            if target in names and not state["sent"] and "PREPARE-WORK-SENTINEL" in serialized:
                state["sent"] = True
                content = {"type": "tool_use", "id": "toolu_worktree", "name": target,
                           "input": {"repo": "code", "item": 1, "prompt": "DELEGATED-WORK-SENTINEL"}}
                stop = "tool_use"
            else:
                if "RESUME-WORKTREE-SENTINEL" in serialized:
                    text = "LOCAL-WORKTREE-RESUME"
                elif "DELEGATED-WORK-SENTINEL" in serialized and "PREPARE-WORK-SENTINEL" not in serialized:
                    text = "LOCAL-DELEGATED-ANSWER"
                elif state["result_seen"]:
                    text = "LOCAL-WORKTREE-READY"
                else:
                    text = "NO-WORKTREE-YET"
                content = {"type": "text", "text": text}
                stop = "end_turn"
            reply = {"type": "message", "id": f"msg_worktree_{len(state['calls'])}",
                     "role": "assistant", "model": body["model"],
                     "usage": {"input_tokens": 20, "output_tokens": 10},
                     "stop_reason": stop, "stop_sequence": None, "content": [content]}
            self.send_response(200)
            if body.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                events = [{"type": "message_start", "message": {**reply, "content": [], "stop_reason": None}}]
                if content["type"] == "text":
                    events.extend([
                        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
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

    with tempfile.TemporaryDirectory(prefix="botinuum-worktree-native-") as tmp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                root = Path(tmp).resolve()
                home = root / "home"
                home.mkdir()
                bin_dir = root / "bin"
                bin_dir.mkdir()
                (bin_dir / "claude").symlink_to(claude)
                bot = root / "bot"
                env = {"PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}", "HOME": str(home),
                       "TERM": "xterm-256color", "LANG": "C.UTF-8",
                       "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1",
                       "ENABLE_TOOL_SEARCH": "false"}
                def cli(*parts):
                    return subprocess.check_output([binary, *parts], env=env, timeout=60, text=True)
                cli("bot", "init", "--agent", "claude", "--id", "worktree",
                    "--dir", bot, "--profile", "dedicated",
                    "--protect-control" if args.protect_control else "--no-protect-control")
                work = bot / "work" if args.protect_control else bot
                db = work / "items.sqlite"
                source = root / "source"
                source.mkdir()
                def git(*parts):
                    return subprocess.check_output(["git", "-C", source, *parts], env=env, timeout=15, text=True)
                git("init", "--quiet")
                (source / "source.txt").write_text("unchanged", encoding="utf-8")
                git("add", ".")
                git("-c", "user.name=Smoke", "-c", "user.email=smoke@example.invalid", "commit", "--quiet", "-m", "fixture")
                source_head = git("rev-parse", "HEAD")
                config_path = bot / "bot.json"
                config = json.loads(config_path.read_text())
                config["worktreeRepositories"] = {"code": str(source)}
                config_path.write_text(json.dumps(config), encoding="utf-8")
                added = json.loads(cli("--db", db, "--bot", "worktree", "add",
                                       "--key", "code", "--title", "Code task", "--json"))
                assert added["id"] == 1
                task_path = work / "project-worktrees/repositories/code/tasks/item-1"
                config_home = bot / "profile"
                cfg = config_home / ".claude"
                settings_env = {
                    "ANTHROPIC_API_KEY": "fixture-only-key",
                    "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}",
                    "DISABLE_TELEMETRY": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
                    "DISABLE_AUTOUPDATER": "1", "ENABLE_TOOL_SEARCH": "false",
                    "NO_PROXY": "localhost,127.0.0.1", "no_proxy": "localhost,127.0.0.1"}
                (cfg / "settings.json").write_text(json.dumps({
                    "env": settings_env, "permissions": {"defaultMode": "default"},
                }), encoding="utf-8")
                projects = {str(path): {"hasTrustDialogAccepted": True, "allowedTools": [],
                                        "hasCompletedProjectOnboarding": True}
                            for path in (work, task_path)}
                initial_settings = {"hasCompletedOnboarding": True, "numStartups": 10,
                                    "theme": "dark", "projects": projects,
                                    "customApiKeyResponses": {"approved": ["fixture-only-key"], "rejected": []}}
                for path in (config_home / ".claude.json", cfg / ".claude.json"):
                    path.write_text(json.dumps(initial_settings), encoding="utf-8")

                def native(command, prompt, answer):
                    child = pexpect.spawn(str(binary), ["--db", str(db), "bot", *command, "--dir", str(bot)],
                                          env=env, cwd=str(work), encoding="utf-8", timeout=50,
                                          dimensions=(36, 120))
                    try:
                        if command[0] == "worktree":
                            # The repository lives under the bot's own
                            # CLAUDE.md; native Claude may ask whether to
                            # follow ancestor external imports. Explicitly
                            # decline (Esc per native prompt). Botinuum
                            # already injects the root context itself.
                            event = child.expect([
                                r"external(?:\x1b\[[0-9;]*[A-Za-z])* *imports",
                                "LOCAL-DELEGATED-ANSWER",
                            ])
                            if event == 0:
                                # Wait until Claude has fully rendered its
                                # choices and initialized the terminal input
                                # listener, not merely the first label.
                                child.expect(r"esc(?:\x1b\[[0-9;]*[A-Za-z])* *to(?:\x1b\[[0-9;]*[A-Za-z])* *disable")
                                time.sleep(1.0)
                                child.send("\x1b")
                                child.expect("LOCAL-DELEGATED-ANSWER")
                        child.expect("❯")
                        time.sleep(2)
                        child.send(prompt)
                        time.sleep(0.5)
                        child.send("\r")
                        child.expect(answer)
                        time.sleep(1)
                        child.send("/exit")
                        time.sleep(0.5)
                        child.send("\r")
                        child.expect(pexpect.EOF)
                    except (pexpect.TIMEOUT, pexpect.EOF) as exc:
                        raise AssertionError(f"Native worktree smoke failed: {child.before[-3000:]}") from exc
                    finally:
                        child.close(force=True)
                    assert child.exitstatus == 0, (child.exitstatus, child.signalstatus)

                native(["chat", "open"], "PREPARE-WORK-SENTINEL", "LOCAL-WORKTREE-READY")
                assert state["sent"] and state["result_seen"]
                assert task_path.is_dir()
                assert json.loads(config_path.read_text()) == config
                info = json.loads(cli("bot", "worktree", "show", "--dir", bot, "--item", "1", "--json"))
                assert info["worktree"] == str(task_path) and info["ready"] and info["delegation_id"], info
                queued = json.loads(cli("bot", "chat", "queue", "--dir", bot, "--json"))
                assert len(queued) == 1 and queued[0]["id"] == info["delegation_id"], queued
                assert queued[0]["status"] == "succeeded", queued
                assert queued[0]["details"] == "LOCAL-DELEGATED-ANSWER", queued
                session_file = bot / "chats/task-wt-1/state.json"
                session_id = json.loads(session_file.read_text())["session_id"]
                assert session_id != json.loads((bot / "state.json").read_text())["session_id"]
                native(["worktree", "open", "--item", "1"],
                       "RESUME-WORKTREE-SENTINEL", "LOCAL-WORKTREE-RESUME")
                assert json.loads(session_file.read_text())["session_id"] == session_id
                resumed = [b for b in state["calls"]
                           if "RESUME-WORKTREE-SENTINEL" in json.dumps(b.get("messages"))]
                assert resumed and "DELEGATED-WORK-SENTINEL" in json.dumps(resumed[-1]["messages"])
                assert "LOCAL-DELEGATED-ANSWER" in json.dumps(resumed[-1]["messages"])
                assert "item #1" in json.dumps(resumed[-1].get("system"))
                transcripts = list((cfg / "projects").glob(f"*/{session_id}.jsonl"))
                assert len(transcripts) == 1 and "project-worktrees" in str(transcripts[0]), transcripts
                cli("bot", "chat", "drain", "--dir", bot)
                assert json.loads(cli("bot", "chat", "queue", "--dir", bot, "--json")) == queued
                assert git("rev-parse", "HEAD") == source_head
                assert git("status", "--short") == ""
                print(f"Native Claude MCP delegated worktree then native reopen of same task session {session_id}; local provider only.")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
