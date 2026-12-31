"""Optional native Claude Code smoke test with a loopback model double.

Requires Python 3, pexpect, a compiled Botinuum, and Claude Code >= 2.1.257.
Verified with Claude Code 2.1.353. No real account or model calls are used.

    python3 tests/claude_interactive_smoke.py target/debug/botinuum --claude /path/to/claude

A disposable profile is used; `--profile dedicated --protect-control` also
exercises Landlock on a supported Linux/WSL2 kernel. The script does not read
or copy your normal Claude configuration or credentials.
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

from mcp_smoke_fixture import add_bot_tools, assert_bot_tools
import time

import pexpect


def descendant_holds_lease(pid, lock_path):
    """The native process, not merely its Botinuum launcher, holds the lease."""
    pending = [pid]
    while pending:
        parent = pending.pop()
        try:
            children = Path(f"/proc/{parent}/task/{parent}/children").read_text().split()
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            continue
        for child in children:
            pending.append(int(child))
            try:
                for descriptor in Path(f"/proc/{child}/fd").iterdir():
                    try:
                        if descriptor.readlink() == lock_path:
                            return True
                    except (FileNotFoundError, ProcessLookupError, PermissionError):
                        pass
            except (FileNotFoundError, ProcessLookupError, PermissionError):
                pass
    return False


def smoke(binary, claude, profile, protect, root, requests, server_url):
    bot = root / "bot"
    home = root / "home"
    home.mkdir()
    bin_dir = root / "bin"
    bin_dir.mkdir()
    (bin_dir / "claude").symlink_to(claude)

    # Construct a minimal, isolated environment: no existing auth, provider
    # credentials, proxy, hooks, plugins or settings from the user's account.
    env = {
        "PATH": f"{bin_dir}{os.pathsep}{os.environ['PATH']}",
        "HOME": str(home),
        "TERM": "xterm-256color",
        "LANG": "C.UTF-8",
        "NO_PROXY": "localhost,127.0.0.1",
        "no_proxy": "localhost,127.0.0.1",
    }
    subprocess.run(
        [
            binary, "bot", "init", "--agent", "claude", "--id", "smoke",
            "--dir", bot, "--profile", profile,
            "--protect-control" if protect else "--no-protect-control",
        ],
        env=env, check=True, timeout=15,
    )
    def model_settings(model, effort):
        subprocess.run([binary, "bot", "configure", "--dir", bot, "--model", model, "--reasoning-effort", effort],
                       env=env, check=True, timeout=15)

    model_settings("claude-sonnet-4-6", "low")
    work = bot / "work" if protect else bot
    add_bot_tools(bot, binary, env)
    if profile == "dedicated":
        home = bot / "profile"
    cfg = home / ".claude"
    cfg.mkdir(exist_ok=True)
    env["CLAUDE_CONFIG_DIR"] = str(cfg)
    settings_env = {
        "ANTHROPIC_API_KEY": "fake-key",
        "ANTHROPIC_BASE_URL": server_url,
        "DISABLE_TELEMETRY": "1",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "DISABLE_AUTOUPDATER": "1",
        "NO_PROXY": "localhost,127.0.0.1",
        "no_proxy": "localhost,127.0.0.1",
    }
    (cfg / "settings.json").write_text(json.dumps({
        "env": settings_env,
        "permissions": {"defaultMode": "default", "ask": ["Bash"]},
    }), encoding="utf-8")
    if profile == "shared":
        env.update(settings_env)
    initial_settings = {
        "hasCompletedOnboarding": True,
        "numStartups": 10,
        "theme": "dark",
        "projects": {
            str(work): {
                "hasTrustDialogAccepted": True,
                "allowedTools": [],
                "hasCompletedProjectOnboarding": True,
            }
        },
        "customApiKeyResponses": {
            "approved": ["fake-key"],
            "rejected": [],
        },
    }
    for path in (home / ".claude.json", cfg / ".claude.json"):
        path.write_text(json.dumps(initial_settings), encoding="utf-8")

    def native(prompt=None, check_permission=False):
        child = pexpect.spawn(
            str(binary), ["bot", "chat", "open", "--dir", str(bot)],
            env=env, cwd=str(work), encoding="utf-8", timeout=40,
            dimensions=(32, 100),
        )
        try:
            child.expect("❯")
            time.sleep(2)
            if Path(f"/proc/{os.getpid()}/task/{os.getpid()}/children").is_file():
                assert descendant_holds_lease(child.pid, bot / ".run.lock"), (
                    "Native engine did not inherit the execution lease"
                )
            if prompt:
                child.send(prompt)
                time.sleep(0.5)
                child.send("\r")
                if check_permission:
                    gap = r"(?:\s|\x1b\[[0-?]*[ -/]*[@-~])+"
                    child.expect(gap.join(["Do", "you", "want", "to", "proceed"]))
                    child.expect(gap.join(["esc", "to", "cancel"]))
                    decisions = json.loads(subprocess.check_output(
                        [binary, "bot", "decisions", "--dir", bot], env=env, timeout=5,
                    ))
                    assert decisions[0]["native_permissions"] == [
                        {"agent": "claude", "thread": "main", "tool": "Bash"},
                    ], decisions
                    time.sleep(1)
                    child.send("\x1b")
                    deadline = time.monotonic() + 8
                    while time.monotonic() < deadline:
                        decisions = json.loads(subprocess.check_output(
                            [binary, "bot", "decisions", "--dir", bot], env=env, timeout=5,
                        ))
                        if decisions[0]["native_chat"] and not decisions[0]["native_permissions"]:
                            break
                        time.sleep(0.2)
                    else:
                        raise AssertionError(f"Cancelled permission still visible: {decisions}")
                else:
                    child.expect("LOCAL-ANSWER")
                time.sleep(2)
            child.send("/exit")
            time.sleep(0.5)
            child.send("\r")
            child.expect(pexpect.EOF)
        except (pexpect.TIMEOUT, pexpect.EOF) as exc:
            raise AssertionError(f"Native UI prompt/exit not observed: {child.before[-3000:]}") from exc
        finally:
            child.close(force=True)
        assert child.exitstatus == 0, (child.exitstatus, child.signalstatus)
        if check_permission:
            decisions = json.loads(subprocess.check_output(
                [binary, "bot", "decisions", "--dir", bot], env=env, timeout=5,
            ))
            assert not decisions[0]["native_permissions"], decisions

    state_path = bot / "state.json"

    def session_id():
        return json.loads(state_path.read_text(encoding="utf-8"))["session_id"]

    soul = bot / "SOUL.md"
    soul.write_text("PAPRIKA-NATIVE", encoding="utf-8")
    native()
    assert not state_path.exists(), "A first empty chat must not reserve an unknown session"
    native("NATIVE-INITIAL-SENTINEL")
    original_id = session_id()
    transcript = list((cfg / "projects").glob(f"*/{original_id}.jsonl"))
    assert len(transcript) == 1
    model_settings("claude-opus-4-6", "high")
    soul.write_text("CUMIN-WAKE", encoding="utf-8")
    # Exercise the actual host scheduler (not an externally supplied cron or
    # direct wake command) through a protected native-session continuation.
    subprocess.run(
        [binary, "bot", "chat", "new", "--dir", bot, "--name", "scheduler-results"],
        env=env, cwd=work, check=True, timeout=15,
    )
    config_path = bot / "bot.json"
    config = json.loads(config_path.read_text(encoding="utf-8"))
    config["triggers"]["native-continuation"] = {
        "type": "schedule", "prompt": "HEADLESS-SENTINEL",
        "schedule": {"cron": "* * * * *", "timezone": "UTC"},
        "preCheck": {"type": "command", "command": "/bin/sh",
                     "args": ["-c", "printf scheduler-check; test -f MEMORY.md"],
                     "timeoutSeconds": 3},
        "destination": {"type": "thread", "thread": "scheduler-results"},
    }
    config_path.write_text(json.dumps(config), encoding="utf-8")
    scheduled = subprocess.run(
        [binary, "bot", "scheduler", "tick", "--root", root, "--json"],
        env=env, cwd=work, check=True, timeout=45, capture_output=True, text=True,
    )
    report = json.loads(scheduled.stdout)
    assert len(report) == 1 and report[0]["directory"] == str(bot), report
    events = report[0]["events"]
    assert len(events) == 1 and events[0]["status"] == "finished", report
    assert events[0]["trigger"] == "native-continuation", report
    scheduled_runs = [
        run for run in (json.loads(path.read_text(encoding="utf-8"))
                        for path in (bot / "runs").glob("*.json"))
        if run.get("trigger_name") == "native-continuation"
    ]
    assert len(scheduled_runs) == 1, scheduled_runs
    assert scheduled_runs[0]["status"] == "succeeded", scheduled_runs
    assert scheduled_runs[0]["scheduled_at_unix"] == events[0]["scheduled_at_unix"], scheduled_runs
    assert scheduled_runs[0]["session_id"] == original_id, scheduled_runs
    precheck = scheduled_runs[0]["precheck"]
    assert precheck["decision"] == "allowed", precheck
    assert precheck["command"]["status"] == "succeeded", precheck
    assert precheck["command"]["stdout"] == "scheduler-check", precheck
    run_id = scheduled_runs[0]["id"]
    delivery = json.loads((bot / "deliveries" / f"{run_id}.json").read_text(encoding="utf-8"))
    assert delivery["report"]["status"] == "delivered", delivery
    assert delivery["report"]["attempts"] == 1, delivery
    inbox = json.loads((bot / "deliveries" / "threads" / "scheduler-results" / f"{run_id}.json").read_text(encoding="utf-8"))
    assert inbox == delivery["envelope"], inbox
    assert inbox["source_thread"] == "main" and "LOCAL-ANSWER" in inbox["response"], inbox
    assert not (bot / "chats" / "scheduler-results" / "state.json").exists(), "Result delivery must not run a model turn"
    assert session_id() == original_id
    model_settings("claude-sonnet-4-6", "medium")
    soul.write_text("GINGER-NATIVE-RESUME", encoding="utf-8")
    native("NATIVE-FINAL-SENTINEL")
    assert session_id() == original_id
    assert list((cfg / "projects").glob(f"*/{original_id}.jsonl")) == transcript

    def turn_request(prompt):
        # A provider may append system reminders to the final message. Filter
        # by the synthetic prompt anywhere in the messages, and then check
        # the distinct mission sentinel for the specific turn below.
        candidates = [
            json.dumps(body, ensure_ascii=False)
            for body in requests
            if body.get("messages") and prompt in json.dumps(body["messages"], ensure_ascii=False)
        ]
        return candidates

    initial = turn_request("NATIVE-INITIAL-SENTINEL")
    middle = turn_request("HEADLESS-SENTINEL")
    final = turn_request("NATIVE-FINAL-SENTINEL")
    assert any("PAPRIKA-NATIVE" in body for body in initial), (
        "Initial SOUL missing", [(len(body), "PAPRIKA-NATIVE" in body) for body in initial],
    )
    assert any(
        "NATIVE-INITIAL-SENTINEL" in body and "CUMIN-WAKE" in body
        for body in middle
    ), "Headless resume did not receive prior native turn and fresh SOUL"
    assert any(
        "NATIVE-INITIAL-SENTINEL" in body and "HEADLESS-SENTINEL" in body
        and "GINGER-NATIVE-RESUME" in body for body in final
    ), "Native resume did not receive prior headless turn and fresh SOUL"
    exact_turns = []
    for candidates, marker, model, effort in ((initial, "PAPRIKA-NATIVE", "claude-sonnet-4-6", "low"),
                                               (middle, "CUMIN-WAKE", "claude-opus-4-6", "high"),
                                               (final, "GINGER-NATIVE-RESUME", "claude-sonnet-4-6", "medium")):
        # The prior user messages also appear in later requests. Match the
        # freshly injected mission in the current system prompt, not history.
        exact = [body for body in candidates if marker in json.dumps(json.loads(body).get("system"))]
        assert exact, (marker, "no current-system mission")
        payload = json.loads(exact[-1])
        assert payload["model"] == model, payload["model"]
        assert payload["output_config"]["effort"] == effort, payload["output_config"]
        exact_turns.append(exact[-1])
    assert_bot_tools(exact_turns, work)
    assert all("mcp__btu_inventory_" in body for body in exact_turns), "Common MCP tools missing from Claude model context"
    print(f"{profile}, protected={protect}: native/headless/native same session {original_id}")
    native("NATIVE-PERMISSION-SENTINEL", check_permission=True)
    print("Claude: real terminal permission appeared in the inbox and cleared on cancellation.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--claude", type=Path, default=shutil.which("claude"))
    parser.add_argument("--profile", choices=["shared", "dedicated"], default="shared")
    parser.add_argument("--protect-control", action="store_true")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not args.claude:
        parser.error("Claude Code not found; supply --claude")
    claude = Path(args.claude).resolve(strict=True)
    requests = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b"{}")

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            if not self.path.startswith("/v1/messages"):
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(b"{}")
                return
            requests.append(data)
            last_message = data["messages"][-1]
            permission_probe = last_message.get("role") == "user" and any(
                block.get("type") == "text" and block.get("text") == "NATIVE-PERMISSION-SENTINEL"
                for block in (last_message["content"] if isinstance(last_message["content"], list)
                              else [{"type": "text", "text": last_message["content"]}])
            )
            message = {
                "id": f"msg_test_{len(requests)}", "type": "message",
                "role": "assistant", "model": data.get("model", "claude-opus-5-5"),
                "content": [], "stop_reason": None, "stop_sequence": None,
                "usage": {"input_tokens": 20, "output_tokens": 0},
            }
            self.send_response(200)
            if data.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                events = [
                    {"type": "message_start", "message": message},
                    {"type": "content_block_start", "index": 0,
                     "content_block": {"type": "text", "text": ""}},
                    {"type": "content_block_delta", "index": 0,
                     "delta": {"type": "text_delta", "text": "LOCAL-ANSWER"}},
                    {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {
                        "stop_reason": "end_turn", "stop_sequence": None},
                     "usage": {"output_tokens": 3}},
                    {"type": "message_stop"},
                ]
                if permission_probe:
                    events[1] = {
                        "type": "content_block_start", "index": 0, "content_block": {
                            "type": "tool_use", "id": "toolu_permission_test", "name": "Bash", "input": {},
                        },
                    }
                    events[2]["delta"] = {"type": "input_json_delta", "partial_json": json.dumps({
                        "command": "printf native-permission-smoke", "description": "Exercice local de permission",
                    })}
                    events[4]["delta"]["stop_reason"] = "tool_use"
                for event in events:
                    self.wfile.write(
                        f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode()
                    )
                    self.wfile.flush()
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                message.update(
                    content=[{"type": "text", "text": "LOCAL-ANSWER"}],
                    stop_reason="end_turn",
                )
                self.wfile.write(json.dumps(message).encode())

        def log_message(self, *_):
            pass

    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            with tempfile.TemporaryDirectory(prefix="botinuum-claude-native-") as tmp:
                smoke(
                    binary, claude, args.profile, args.protect_control,
                    Path(tmp).resolve(), requests,
                    f"http://127.0.0.1:{server.server_port}",
                )
        finally:
            server.shutdown()
            thread.join()


if __name__ == "__main__":
    main()
