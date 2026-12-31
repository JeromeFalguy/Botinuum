"""Exercise the real Codex 0.149 terminal with an isolated mock provider.

Usage (Linux/WSL, PTY and Codex native sandbox available):
    python3 tests/codex_interactive_smoke.py target/debug/botinuum

No user auth, external model requests or paid tokens. This test intentionally
never disables Codex's sandbox or Botinuum's Landlock protection to work around
CI restrictions. It tests a native-first session and wake/native/wake continuity.
"""

import argparse
import errno
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import tempfile
import termios
import threading

from mcp_smoke_fixture import (add_bot_tools, assert_bot_tools, assert_codex_mcp_surface,
                               namespace_child, has_tool_search)
import time


CSI = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")


def descendant_holds_lock(pid, expected):
    """Verify native engine descendants inherit the actual lock descriptor."""
    pending = [pid]
    seen = {pid}
    while pending:
        parent = pending.pop()
        try:
            children = Path(f"/proc/{parent}/task/{parent}/children").read_text().split()
        except FileNotFoundError:
            continue
        for child in map(int, children):
            if child in seen:
                continue
            seen.add(child)
            pending.append(child)
            try:
                descriptors = list(Path(f"/proc/{child}/fd").iterdir())
            except FileNotFoundError:
                continue
            for fd in descriptors:
                try:
                    if os.readlink(fd) == str(expected):
                        return True
                except FileNotFoundError:
                    continue
    return False


def wait_for_native_turn(binary, bot, env, prompt, response, requests,
                         ready_marker=b"gpt-5.3-codex default", check_permission=False):
    """Use a genuine controlling terminal; do not mock Codex or its stdin."""
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(str(binary), [str(binary), "bot", "chat", "open", "--dir", str(bot)], env)
    screen = bytearray()
    before = len(requests)
    phase = "loading"
    reviewed_hooks = False
    decided_permission = False
    typed_offset = 0
    last_output = time.monotonic()
    exit_status = None
    deadline = time.monotonic() + 60

    def native_permissions():
        rows = json.loads(subprocess.check_output(
            [binary, "bot", "decisions", "--dir", bot], env=env, timeout=5,
        ))
        return rows[0]["native_permissions"]

    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 35, 120, 0, 0))
        while time.monotonic() < deadline:
            if select.select([fd], [], [], 0.2)[0]:
                try:
                    data = os.read(fd, 65_536)
                except OSError as exc:
                    if exc.errno != errno.EIO:
                        raise
                    break
                if not data:
                    break
                screen.extend(data)
                last_output = time.monotonic()
                # Answer only terminal-probe queries, as a simple VT100 terminal.
                if b"\x1b[6n" in data:
                    os.write(fd, b"\x1b[1;1R")
                if b"\x1b[c" in data:
                    os.write(fd, b"\x1b[?1;2c")
                if b"\x1b[?u" in data:
                    os.write(fd, b"\x1b[?0u")
            plain = CSI.sub(b"", screen)
            quiet = time.monotonic() - last_output >= 0.4
            if phase == "loading" and not reviewed_hooks and b"Hooks need review" in plain and quiet:
                # This disposable profile contains only the Botinuum observer.
                # Exercise the native trust prompt before using those hooks.
                os.write(fd, b"\x1b[B\r")
                reviewed_hooks = True
                continue
            # Codex renders a provisional blank composer during "Resuming
            # session…"; Enter during that phase may be buffered or lost. The
            # configured model/reasoning footer appears only after the actual
            # session configuration has arrived. Wait for it and a stable frame.
            if (phase == "loading" and (bot / "state.json").exists()
                    and ready_marker in plain and quiet):
                assert len(requests) == before, "Unexpected bootstrap model request"
                assert descendant_holds_lock(pid, bot / ".run.lock"), "Aucun descendant natif ne conserve le verrou .run.lock"
                typed_offset = len(screen)
                os.write(fd, prompt.encode())
                phase = "typed"
            elif (phase == "typed" and quiet
                  and prompt.encode() in CSI.sub(b"", screen[typed_offset:])):
                # Send exactly one Enter, after Codex has visibly rendered the
                # draft in its actual composer; don't submit during startup.
                assert len(requests) == before, "A draft without Enter was unexpectedly sent"
                os.write(fd, b"\r")
                phase = "submitted"
            elif (phase == "submitted" and check_permission and not decided_permission
                  and b"Wouldyouliketorunthefollowingcommand?" in b"".join(plain.split()) and quiet):
                permissions = native_permissions()
                assert permissions == [{"agent": "codex", "thread": "main", "tool": "Bash"}], permissions
                os.write(fd, b"y")
                decided_permission = True
            elif (phase == "submitted" and response.encode() in plain and quiet):
                if check_permission:
                    assert decided_permission and not native_permissions()
                assert len(requests) == before + (2 if check_permission else 1)
                typed_offset = len(screen)
                os.write(fd, b"/exit")
                phase = "exit_typed"
            elif (phase == "exit_typed" and quiet
                  and b"/exit" in CSI.sub(b"", screen[typed_offset:])):
                os.write(fd, b"\r")
                phase = "exiting"
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                exit_status = status
                break
        if exit_status is None:
            # PTY EOF can arrive a little before the child is reaped.
            for _ in range(10):
                done, status = os.waitpid(pid, os.WNOHANG)
                if done:
                    exit_status = status
                    break
                time.sleep(0.1)
        transcript = CSI.sub(b"", screen).decode(errors="replace")[-4000:]
        assert phase == "exiting" and exit_status is not None, (phase, len(requests) - before, transcript)
        assert os.waitstatus_to_exitcode(exit_status) == 0, transcript
        assert len(requests) == before + (2 if check_permission else 1), (len(requests), before, transcript)
    finally:
        if exit_status is None:
            try:
                os.killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)


def smoke(binary, provider_url, requests, root, probe):
    # Use only a fresh isolated CLI configuration and an explicit loopback model.
    root.mkdir()
    env = {"PATH": os.environ["PATH"], "HOME": str(root), "CODEX_HOME": str(root / "unused"),
           "TERM": "xterm-256color", "LANG": "C.UTF-8", "NO_PROXY": "localhost,127.0.0.1",
           "no_proxy": "localhost,127.0.0.1"}
    bot = root / "bot"
    subprocess.run([binary, "bot", "init", "--agent", "codex", "--id", "smoke",
                    "--profile", "dedicated", "--dir", bot], env=env, check=True, timeout=15)
    home = bot / "profile/.codex"
    workspace = bot / "work"
    (home / "config.toml").write_text(f'''model_provider = "mock"
model = "gpt-5.3-codex"
check_for_update_on_startup = false
disable_paste_burst = true
[analytics]
enabled = false
[model_providers.mock]
name = "Botinuum local model double"
base_url = "{provider_url}"
wire_api = "responses"
[projects.{json.dumps(str(bot))}]
trust_level = "trusted"
[projects.{json.dumps(str(workspace))}]
trust_level = "trusted"
''', encoding="utf-8")
    (bot / "bot.json").write_text(json.dumps({
        **json.loads((bot / "bot.json").read_text()),
        "systemPromptMode": "replace",
        "codexNetworkAccess": False,
        "triggers": {
            "signal": {"type": "event", "prompt": "WAKE_FINAL"},
            "periodic": {"type": "schedule", "prompt": "WAKE_SECOND",
                         "schedule": {"cron": "* * * * *", "timezone": "UTC"},
                         "thread": {"type": "main"}},
        },
    }), encoding="utf-8")
    add_bot_tools(bot, binary, env)
    original_agents = (bot / "AGENTS.md").read_text() + "\nROOT_AGENTS_ORIGINAL\n"
    (bot / "AGENTS.md").write_text(original_agents, encoding="utf-8")
    (workspace / "AGENTS.md").write_text("WORK_AGENTS_ORIGINAL", encoding="utf-8")
    (workspace / ".git").mkdir()  # A nested marker must not hide the protected root.
    (workspace / "MEMORY.md").write_text("MEMENTO_CODEX", encoding="utf-8")
    requests.clear()
    session_ids = []

    def state_id():
        session_ids.append(json.loads((bot / "state.json").read_text())["session_id"])

    def model_settings(model, effort):
        subprocess.run([binary, "bot", "configure", "--dir", bot, "--model", model, "--reasoning-effort", effort],
                       env=env, check=True, timeout=15)

    model_settings("gpt-5.3-codex", "low")
    (bot / "SOUL.md").write_text("MISSION_NATIVE_FIRST", encoding="utf-8")
    wait_for_native_turn(binary, bot, env, "NATIVE_FIRST", "LOCAL_TEST_1", requests, b"gpt-5.3-codex low")
    state_id()
    model_settings("gpt-5.2-codex", "high")
    (bot / "SOUL.md").write_text("MISSION_WAKE", encoding="utf-8")
    tick = subprocess.check_output([binary, "bot", "scheduler", "tick", "--root", root, "--json"],
                                   env=env, timeout=30)
    events = json.loads(tick)[0]["events"]
    assert len(events) == 1 and events[0]["status"] == "finished", events
    runs = [json.loads(path.read_text()) for path in (bot / "runs").glob("*.json")]
    scheduled = [run for run in runs if run.get("trigger_name") == "periodic"]
    assert len(scheduled) == 1 and scheduled[0]["status"] == "succeeded", scheduled
    assert scheduled[0]["session_id"] == session_ids[0], scheduled
    assert scheduled[0]["scheduled_at_unix"] == events[0]["scheduled_at_unix"], scheduled
    state_id()
    model_settings("gpt-5.3-codex", "medium")
    (bot / "SOUL.md").write_text("MISSION_NATIVE_NEXT", encoding="utf-8")
    wait_for_native_turn(binary, bot, env, "NATIVE_THIRD", "LOCAL_TEST_3", requests, b"gpt-5.3-codex medium")
    state_id()
    model_settings("gpt-5.2-codex", "low")
    (bot / "SOUL.md").write_text("MISSION_FINAL", encoding="utf-8")
    subprocess.run([binary, "bot", "wake", "--dir", bot, "--trigger", "signal",
                    "--event-id", "test-1"], env=env, check=True, timeout=30)
    state_id()

    assert_bot_tools([json.dumps(body, ensure_ascii=False) for body in requests], workspace)
    for body in requests:
        assert_codex_mcp_surface(body)
    assert len(set(session_ids)) == 1, session_ids
    assert len(requests) == 4, len(requests)
    bodies = [json.dumps(body, ensure_ascii=False) for body in requests]
    for i, marker in enumerate(("MISSION_NATIVE_FIRST", "MISSION_WAKE", "MISSION_NATIVE_NEXT", "MISSION_FINAL")):
        assert marker in bodies[i], (marker, bodies[i][-2000:])
        assert "MEMENTO_CODEX" in bodies[i]
        assert "items.sqlite" in bodies[i]
        assert "ROOT_AGENTS_ORIGINAL" in bodies[i]
        assert "WORK_AGENTS_ORIGINAL" in bodies[i]
        assert requests[i]["instructions"].startswith("# Botinuum")
    for body, (model, effort) in zip(requests, (("gpt-5.3-codex", "low"), ("gpt-5.2-codex", "high"),
                                                ("gpt-5.3-codex", "medium"), ("gpt-5.2-codex", "low"))):
        assert body["model"] == model, body["model"]
        assert body["reasoning"]["effort"] == effort, body.get("reasoning")
    assert "NATIVE_FIRST" in bodies[1] and "LOCAL_TEST_1" in bodies[1]
    assert "WAKE_SECOND" in bodies[2] and "LOCAL_TEST_2" in bodies[2]
    assert "NATIVE_THIRD" in bodies[3] and "LOCAL_TEST_3" in bodies[3]
    assert (bot / "AGENTS.md").read_text() == original_agents
    assert (workspace / "AGENTS.md").read_text() == "WORK_AGENTS_ORIGINAL"
    assert ((bot / "AGENTS.override.md").stat().st_mode & 0o777) == 0o600
    # Real tool round trips against the model double. The pinned engine
    # advertises deferred MCP functions only after the native tool_search
    # request. Require the exact namespace child before issuing the call,
    # then require the exact matching function_call_output and inspect SQLite.
    def run_probe(server, key, tool="add", arguments=None):
        probe.clear()
        if arguments is None:
            arguments = {"key": key, "title": "Local test item"}
        probe.update(server=server, key=key, tool=tool, arguments=arguments, stage="start")
        before = len(requests)
        subprocess.run([binary, "bot", "run", "--dir", bot, "--prompt", f"MCP_PROBE {key}"],
                       env=env, check=True, timeout=30)
        assert probe["stage"] == "done", probe
        assert len(requests) - before in (2, 3), len(requests) - before
        output = probe["output"]
        probe.clear()
        return output

    builtin_output = run_probe("botinuum_todo", "smoke-codex-todo")
    assert "approval policy is never" not in json.dumps(builtin_output)
    builtin_items = json.loads(subprocess.check_output(
        [binary, "--db", workspace / "items.sqlite", "--bot", "smoke", "list", "--json"], env=env))
    assert any(item["item_key"] == "smoke-codex-todo" for item in builtin_items), builtin_items
    denied_output = run_probe("inventory", "must-not-add")
    assert "approval policy is never" in json.dumps(denied_output), denied_output
    custom_items = json.loads(subprocess.check_output(
        [binary, "--db", workspace / "inventory.sqlite", "--bot", "inventory", "list", "--json"], env=env))
    assert not custom_items, "A custom MCP write occurred without approval"
    config_path = bot / "bot.json"
    cfg = json.loads(config_path.read_text(encoding="utf-8"))
    cfg["mcpServers"]["inventory"]["allowedTools"] = ["add"]
    config_path.write_text(json.dumps(cfg), encoding="utf-8")
    allowed_output = run_probe("inventory", "explicitly-allowed")
    assert "approval policy is never" not in json.dumps(allowed_output)
    allowed_items = json.loads(subprocess.check_output(
        [binary, "--db", workspace / "inventory.sqlite", "--bot", "inventory", "list", "--json"], env=env))
    assert {item["item_key"] for item in allowed_items} == {"explicitly-allowed"}, allowed_items
    # The actual scoped MCP proposal tool creates only an untrusted draft.
    # Approval belongs to the owner CLI and is bound to the exact preview.
    config_before = config_path.read_bytes()
    proposal = run_probe("botinuum_todo", "propose-schedule", "propose_automation", {
        "name": "morning",
        "trigger": {
            "type": "schedule",
            "prompt": "Prepare the priority review.",
            "schedule": {"cron": "0 9 * * 1-5", "timezone": "UTC"},
            "thread": {"type": "main"},
        },
    })
    assert "pending_confirmation" in json.dumps(proposal), proposal
    assert config_path.read_bytes() == config_before, "Codex proposal must not modify bot.json"
    def owner(action, *extra):
        return json.loads(subprocess.check_output(
            [binary, "bot", "automation-proposal", action, "--dir", bot, *extra],
            env=env, timeout=15))
    pending = owner("list")
    assert len(pending) == 1 and pending[0]["name"] == "morning", pending
    draft_id = pending[0]["id"]
    draft = owner("preview", "--id", draft_id)
    assert draft["trigger"]["prompt"] == "Prepare the priority review."
    assert draft["trigger"]["schedule"] == {"cron": "0 9 * * 1-5", "timezone": "UTC"}
    assert owner("apply", "--id", draft_id, "--expect", draft["revision"])["status"] == "registered"
    assert json.loads(config_path.read_text())["triggers"]["morning"] == draft["trigger"]
    assert json.loads((bot / "state.json").read_text())["session_id"] == session_ids[0]
    # Real scoped task question -> owner answer -> same persistent thread.
    todo = next(item for item in builtin_items if item["item_key"] == "smoke-codex-todo")
    question_output = run_probe("botinuum_todo", "ask-review", "ask_task", {
        "id": todo["id"], "text": "Choose review scope?", "context": "CODEX-QUESTION-CONTEXT"})
    assert "Choose review scope?" in json.dumps(question_output), question_output
    def task(action,*extra):
        return json.loads(subprocess.check_output([binary,"bot","task",action,"--dir",bot,*extra],env=env,timeout=45))
    waits=task("list")
    assert len(waits)==1 and waits[0]["thread"]=="main" and waits[0]["status"]=="waiting_for_user",waits
    question=task("preview","--id",waits[0]["id"])
    answer=task("answer","--id",waits[0]["id"],"--expect",question["revision"],"--text","CODEX-OWNER-ANSWER")
    assert answer["status"]=="succeeded",answer
    resumed=json.dumps(requests[-1])
    assert "CODEX-OWNER-ANSWER" in resumed and "CODEX-QUESTION-CONTEXT" in resumed and "MCP_PROBE ask-review" in resumed
    assert json.loads((bot / "state.json").read_text())["session_id"]==session_ids[0]
    assert task("list")==[]
    print("Codex question: scoped tool call, owner answer in same persistent session.")
    print("Codex proposal: actual scoped MCP draft, exact preview and owner confirmation.")
    print("Codex natif : premier chat, réveil, chat et réveil sur la même session, contexte actualisé.")
    # A real App Server also has to run from the linked task checkout, not the
    # bot root. Assert the exact new conversation, repository instructions,
    # actual todo queue and continuation; the provider remains loopback.
    source = root / "source"
    source.mkdir()
    def git(*args):
        return subprocess.check_output(["git", "-C", source, *args], env=env, timeout=15, text=True)
    git("init", "--quiet")
    (source / "AGENTS.md").write_text("REAL_CODEX_TASK_REPO_MARKER", encoding="utf-8")
    (source / "fixture.txt").write_text("unchanged", encoding="utf-8")
    git("add", ".")
    git("-c", "user.name=Smoke", "-c", "user.email=smoke@example.invalid", "commit", "--quiet", "-m", "fixture")
    head = git("rev-parse", "HEAD")
    config = json.loads(config_path.read_text())
    config["worktreeRepositories"] = {"code": str(source)}
    config_path.write_text(json.dumps(config), encoding="utf-8")
    task = json.loads(subprocess.check_output(
        [binary, "--db", workspace / "items.sqlite", "--bot", "smoke", "add",
         "--key", "real-codex-task", "--title", "Code task", "--json"], env=env, timeout=15))
    item = str(task["id"])
    initial = len(requests)
    worktree = json.loads(subprocess.check_output(
        [binary, "bot", "worktree", "prepare", "--dir", bot, "--item", item,
         "--repo", "code", "--prompt", "CODEX_TASK_DELEGATION_SENTINEL", "--json"], env=env, timeout=60))
    assert worktree["ready"] and worktree["delegation_id"], worktree
    assert len(requests) == initial + 1, len(requests) - initial
    queue = json.loads(subprocess.check_output(
        [binary, "bot", "chat", "queue", "--dir", bot, "--json"], env=env, timeout=15))
    delivery = [row for row in queue if row["id"] == worktree["delegation_id"]]
    assert len(delivery) == 1 and delivery[0]["status"] == "succeeded", queue
    thread_name = worktree["thread"]
    state_file = bot / "chats" / thread_name / "state.json"
    task_session = json.loads(state_file.read_text())["session_id"]
    assert task_session != session_ids[0]
    first = json.dumps(requests[-1], ensure_ascii=False)
    assert "CODEX_TASK_DELEGATION_SENTINEL" in first
    assert "REAL_CODEX_TASK_REPO_MARKER" in first
    assert worktree["worktree"] in first, "Codex's context must identify its actual worktree"
    subprocess.run([binary, "bot", "run", "--dir", bot, "--thread", thread_name,
                    "--prompt", "CODEX_TASK_RESUME_SENTINEL"], env=env, check=True, timeout=45)
    assert json.loads(state_file.read_text())["session_id"] == task_session
    assert json.loads((bot / "state.json").read_text())["session_id"] == session_ids[0]
    final = json.dumps(requests[-1], ensure_ascii=False)
    assert "CODEX_TASK_DELEGATION_SENTINEL" in final and "CODEX_TASK_RESUME_SENTINEL" in final
    assert "REAL_CODEX_TASK_REPO_MARKER" in final
    assert worktree["worktree"] in final
    assert git("rev-parse", "HEAD") == head and not git("status", "--short")
    print("Code task: real protected Codex app-server delegated worktree and exact task continuation.")

    probe["permission"] = True
    wait_for_native_turn(binary, bot, env, "NATIVE-PERMISSION-SENTINEL",
                         "LOCAL-PERMISSION-ANSWER", requests, b"gpt-5.2-codex low", check_permission=True)
    probe.clear()
    print("Codex: real terminal permission appeared in the inbox and cleared after the native decision.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    binary = parser.parse_args().binary.resolve()
    requests = []
    probe = {}

    class Stub(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(404)
            self.end_headers()

        def do_POST(self):
            if self.path != "/v1/responses":
                self.send_response(404)
                self.end_headers()
                return
            length = int(self.headers.get("Content-Length", "0"))
            requests.append(json.loads(self.rfile.read(length)))
            n = len(requests)
            item = {
                "id": f"msg_{n}", "type": "message", "role": "assistant", "status": "completed",
                "phase": "final_answer",
                "content": [{"type": "output_text", "text": f"LOCAL_TEST_{n}", "annotations": []}],
            }
            # The pinned upstream Responses protocol uses tool_search_call
            # and namespaced function_call, not flat mcp__server__tool names.
            # See rust-v0.149.0 core/tests/common/responses.rs.
            if probe.get("permission"):
                call_id = "call-native-permission"
                if probe.get("requested"):
                    outputs = [entry for entry in requests[-1]["input"]
                               if entry.get("type") == "function_call_output" and entry.get("call_id") == call_id]
                    assert len(outputs) == 1 and "NATIVE_PERMISSION_OK" in json.dumps(outputs[0]), outputs
                    item["content"][0]["text"] = "LOCAL-PERMISSION-ANSWER"
                else:
                    item = {
                        "type": "function_call", "call_id": call_id, "name": "exec_command",
                        "arguments": json.dumps({"cmd": "printf NATIVE_PERMISSION_OK",
                                                 "sandbox_permissions": "require_escalated",
                                                 "justification": "Authorship of a harmless local approval fixture"}),
                    }
                    probe["requested"] = True
            elif probe:
                namespace = f"mcp__{probe['server']}"
                call_id = f"call-{probe['key']}"
                search_id = f"search-{probe['key']}"
                body = requests[-1]
                tool = probe["tool"]
                if probe["stage"] == "start" and not namespace_child(body.get("tools", []), namespace, tool):
                    assert has_tool_search(body), "Deferred tool search not advertised"
                    item = {"type": "tool_search_call", "call_id": search_id, "execution": "client",
                            "arguments": {"query": f"{namespace} {tool}" + (" create item" if tool == "add" else " ask task question owner" if tool == "ask_task" else " propose trigger automation")}}
                    probe["stage"] = "search"
                elif probe["stage"] in ("start", "search"):
                    if probe["stage"] == "search":
                        outputs = [i for i in body.get("input", [])
                                   if i.get("type") == "tool_search_output" and i.get("call_id") == search_id]
                        assert len(outputs) == 1, (search_id, "missing search output")
                        assert namespace_child(outputs[0].get("tools", []), namespace, tool), (
                            namespace, [(t.get("type"), t.get("name")) for t in outputs[0].get("tools", [])])
                    item = {"type": "function_call", "call_id": call_id, "namespace": namespace,
                            "name": tool, "arguments": json.dumps(probe["arguments"])}
                    probe["stage"] = "call"
                elif probe["stage"] == "call":
                    outputs = [i for i in body.get("input", [])
                               if i.get("type") == "function_call_output" and i.get("call_id") == call_id]
                    assert len(outputs) == 1, (call_id, "missing function call output")
                    probe["output"] = outputs[0]
                    probe["stage"] = "done"
                else:
                    raise AssertionError(f"Unexpected probe stage {probe['stage']}")
            events = (
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {"id": f"resp_{n}", "status": "completed",
                    "usage": {"input_tokens": 20, "output_tokens": 5, "total_tokens": 25}}},
            ) if item["type"] != "message" else (
                {"type": "response.output_item.added", "item": {**item, "content": []}},
                {"type": "response.output_item.done", "item": item},
                {"type": "response.completed", "response": {"id": f"resp_{n}", "status": "completed",
                    "usage": {"input_tokens": 20, "output_tokens": 5, "total_tokens": 25}}},
            )
            data = "".join(f"data: {json.dumps(event)}\n\n" for event in events).encode()
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix=".botinuum-interactive-smoke-", dir=Path.cwd()) as temp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                smoke(binary, f"http://127.0.0.1:{server.server_port}/v1", requests, Path(temp) / "case", probe)
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
