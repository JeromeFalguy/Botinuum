"""Exercise the actual Claude bare-mode guided preview against loopback only."""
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
    binary = parser.parse_args().binary.resolve()
    requests = []
    answer = "# Mission\n\nPrioriser les MRs à relire sans jamais approuver."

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
            requests.append(body)
            msg = {"id": "msg_preview", "type": "message", "role": "assistant",
                   "model": body["model"], "content": [], "stop_reason": None,
                   "stop_sequence": None, "usage": {"input_tokens": 20, "output_tokens": 0}}
            self.send_response(200)
            if body.get("stream"):
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                for event in [
                    {"type": "message_start", "message": msg},
                    {"type": "content_block_start", "index": 0,
                     "content_block": {"type": "text", "text": ""}},
                    {"type": "content_block_delta", "index": 0,
                     "delta": {"type": "text_delta", "text": answer}},
                    {"type": "content_block_stop", "index": 0},
                    {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None},
                     "usage": {"output_tokens": 12}},
                    {"type": "message_stop"},
                ]:
                    self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
                    self.wfile.flush()
            else:
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                msg.update(content=[{"type": "text", "text": answer}], stop_reason="end_turn")
                self.wfile.write(json.dumps(msg).encode())

        def log_message(self, *_):
            pass

    with tempfile.TemporaryDirectory(prefix="botinuum-guided-preview-") as tmp:
        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                root = Path(tmp)
                original = root / "home"
                original.mkdir()
                (original / ".claude").mkdir()
                (original / ".claude/CLAUDE.md").write_text("PRIVATE_INHERITED_MARKER")
                env = {"PATH": os.environ["PATH"], "HOME": str(original), "LANG": "C.UTF-8",
                       "ANTHROPIC_API_KEY": "fixture-only-fake-key",
                       "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{server.server_port}"}
                bot = root / "bot"
                cmd = [binary, "bot", "create", "--dir", bot, "--id", "reviewer",
                       "--agent", "codex", "--mission", "Trier mes MRs à relire", "--assist-claude"]
                run = subprocess.run(cmd, env=env, text=True, capture_output=True, timeout=60, check=True)
                assert run.stdout == answer + "\n", run.stdout
                assert not bot.exists()
                matching = [body for body in requests if "Trier mes MRs" in json.dumps(body, ensure_ascii=False)]
                assert len(matching) == 1, len(requests)
                assert not matching[0].get("tools"), matching[0].get("tools")
                assert "PRIVATE_INHERITED_MARKER" not in json.dumps(matching[0])
                draft = root / "draft.md"
                edited = run.stdout + "\nDemander ma confirmation avant toute modification."
                draft.write_text(edited)
                subprocess.run([binary, "bot", "create", "--dir", bot, "--id", "reviewer",
                                "--agent", "codex", "--draft", draft, "--apply"], env=env,
                               check=True, timeout=10)
                assert (bot / "SOUL.md").read_text() == edited
                assert len(matching) == len([b for b in requests if "Trier mes MRs" in json.dumps(b, ensure_ascii=False)])
                print("Création assistée : modèle simulé, aucun outil ni profil hérité, confirmation explicite.")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
