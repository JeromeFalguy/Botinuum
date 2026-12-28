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


def wait_for_native_turn(binary, bot, env, prompt, response, requests):
    """Use a genuine controlling terminal; do not mock Codex or its stdin."""
    pid, fd = pty.fork()
    if pid == 0:
        os.execve(str(binary), [str(binary), "bot", "chat", "open", "--dir", str(bot)], env)
    screen = bytearray()
    before = len(requests)
    phase = "loading"
    typed_offset = 0
    last_output = time.monotonic()
    exit_status = None
    deadline = time.monotonic() + 60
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
            # Codex renders a provisional blank composer during "Resuming
            # session…"; Enter during that phase may be buffered or lost. The
            # configured model/reasoning footer appears only after the actual
            # session configuration has arrived. Wait for it and a stable frame.
            if (phase == "loading" and (bot / "state.json").exists()
                    and b"gpt-5.3-codex default" in plain and quiet):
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
            elif (phase == "submitted" and response.encode() in plain and quiet):
                assert len(requests) == before + 1, "Expected one completed model request"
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
        assert len(requests) == before + 1, (len(requests), before, transcript)
    finally:
        if exit_status is None:
            try:
                os.killpg(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)


def smoke(binary, provider_url, requests, root):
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
        "triggers": {"signal": {"type": "event", "prompt": "WAKE_FINAL"}},
    }), encoding="utf-8")
    original_agents = (bot / "AGENTS.md").read_text() + "\nROOT_AGENTS_ORIGINAL\n"
    (bot / "AGENTS.md").write_text(original_agents, encoding="utf-8")
    (workspace / "AGENTS.md").write_text("WORK_AGENTS_ORIGINAL", encoding="utf-8")
    (workspace / ".git").mkdir()  # A nested marker must not hide the protected root.
    (workspace / "MEMORY.md").write_text("MEMENTO_CODEX", encoding="utf-8")
    requests.clear()
    session_ids = []

    def state_id():
        session_ids.append(json.loads((bot / "state.json").read_text())["session_id"])

    (bot / "SOUL.md").write_text("MISSION_NATIVE_FIRST", encoding="utf-8")
    wait_for_native_turn(binary, bot, env, "NATIVE_FIRST", "LOCAL_TEST_1", requests)
    state_id()
    (bot / "SOUL.md").write_text("MISSION_WAKE", encoding="utf-8")
    subprocess.run([binary, "bot", "run", "--dir", bot, "--prompt", "WAKE_SECOND"],
                   env=env, check=True, timeout=30)
    state_id()
    (bot / "SOUL.md").write_text("MISSION_NATIVE_NEXT", encoding="utf-8")
    wait_for_native_turn(binary, bot, env, "NATIVE_THIRD", "LOCAL_TEST_3", requests)
    state_id()
    (bot / "SOUL.md").write_text("MISSION_FINAL", encoding="utf-8")
    subprocess.run([binary, "bot", "wake", "--dir", bot, "--trigger", "signal",
                    "--event-id", "test-1"], env=env, check=True, timeout=30)
    state_id()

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
    assert "NATIVE_FIRST" in bodies[1] and "LOCAL_TEST_1" in bodies[1]
    assert "WAKE_SECOND" in bodies[2] and "LOCAL_TEST_2" in bodies[2]
    assert "NATIVE_THIRD" in bodies[3] and "LOCAL_TEST_3" in bodies[3]
    assert (bot / "AGENTS.md").read_text() == original_agents
    assert (workspace / "AGENTS.md").read_text() == "WORK_AGENTS_ORIGINAL"
    assert ((bot / "AGENTS.override.md").stat().st_mode & 0o777) == 0o600
    print("Codex natif : premier chat, réveil, chat et réveil sur la même session, contexte actualisé.")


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
            events = (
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
                smoke(binary, f"http://127.0.0.1:{server.server_port}/v1", requests, Path(temp) / "case")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
