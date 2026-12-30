"""Real native engines, only disposable dedicated profiles and loopback providers.

No existing account or paid model. Optional --protect-control exercises Landlock.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

OLD = "# Mémoire\n\nREVIEW-PREFERENCE\nREVIEW-PREFERENCE\n"
NEW = "# Mémoire\n\nREVIEW-PREFERENCE\n"
RULE = "botinuum-memory-maintenance"


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("--agent", choices=["claude", "codex"], required=True)
    p.add_argument("--protect-control", action="store_true")
    args = p.parse_args()
    binary = args.binary.resolve(strict=True)
    requests = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass
        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b"{}")
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
            if self.path.startswith("/v1/messages"):
                requests.append(body)
                content = {"type": "text", "text": NEW}
                reply = {"id":"msg_memory", "type":"message", "role":"assistant", "model":body["model"], "usage":{"input_tokens":20,"output_tokens":10}, "stop_reason":"end_turn", "stop_sequence":None, "content":[content]}
                if body.get("stream"):
                    events = [
                        {"type":"message_start","message":{**reply,"content":[],"stop_reason":None}},
                        {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},
                        {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":NEW}},
                        {"type":"content_block_stop","index":0},
                        {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":None},"usage":{"output_tokens":10}},
                        {"type":"message_stop"},
                    ]
                    data = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
                    ctype = "text/event-stream"
                else:
                    data = json.dumps(reply).encode()
                    ctype = "application/json"
            elif self.path.endswith("/responses"):
                requests.append(body)
                item = {"id":"msg_memory","type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":NEW,"annotations":[]}]}
                events = [
                    {"type":"response.output_item.added","item":{**item,"content":[]}},
                    {"type":"response.output_item.done","item":item},
                    {"type":"response.completed","response":{"id":"resp_memory","status":"completed","usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}},
                ]
                data = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
                ctype = "text/event-stream"
            else:
                data = b"{}"
                ctype = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix="botinuum-memory-native-") as temp, http.server.ThreadingHTTPServer(("127.0.0.1",0),Stub) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        root = Path(temp).resolve()
        home = root / "home"; home.mkdir()
        bot = root / "bot"
        env = {"PATH":os.environ["PATH"],"HOME":str(home),"TERM":"xterm-256color","LANG":"C.UTF-8","NO_PROXY":"localhost,127.0.0.1","no_proxy":"localhost,127.0.0.1"}
        def call(*cmd):
            return subprocess.run([binary,"bot",*cmd],env=env,check=True,timeout=60,text=True,capture_output=True).stdout
        try:
            call("init","--dir",str(bot),"--id","memory-smoke","--agent",args.agent,"--profile","dedicated","--protect-control" if args.protect_control else "--no-protect-control")
            work = bot / "work" if args.protect_control else bot
            memory = work / "MEMORY.md"
            memory.write_text(OLD)
            (bot / "SOUL.md").write_text("UNRELATED-PRIVATE-MISSION")
            home = bot / "profile"
            endpoint = f"http://127.0.0.1:{server.server_port}"
            if args.agent == "claude":
                (home / ".claude" / "settings.json").write_text(json.dumps({"env":{"ANTHROPIC_API_KEY":"test-only","ANTHROPIC_BASE_URL":endpoint,"DISABLE_TELEMETRY":"1","CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":"1","DISABLE_AUTOUPDATER":"1"}}))
                call("configure","--dir",str(bot),"--model","claude-sonnet-4-6","--reasoning-effort","low")
            else:
                (home / ".codex" / "config.toml").write_text(f'''model_provider = "mock"\nmodel = "gpt-5.3-codex"\n[model_providers.mock]\nname = "Botinuum local model double"\nbase_url = "{endpoint}/v1"\nwire_api = "responses"\n''')
            call("memory-maintenance","enable","--dir",str(bot),"--cron","* * * * *")
            result = json.loads(call("automation","run","--dir",str(bot),"--trigger",RULE,"--json"))
            assert result["status"] == "succeeded" and result["mode"] == "memory-maintenance" and result["session_id"] is None, result
            assert memory.read_text() == OLD and not (bot / "state.json").exists()
            assert requests, "No real model request to loopback"
            for body in requests:
                serial = json.dumps(body)
                assert "REVIEW-PREFERENCE" in serial and "UNRELATED-PRIVATE-MISSION" not in serial, serial
                tools = body.get("tools",[])
                assert not any("mcp__" in json.dumps(tool) or tool.get("name") in {"Bash","exec_command","shell","apply_patch","Read","Write","Edit"} for tool in tools), tools
            draft = json.loads(call("memory-maintenance","preview","--dir",str(bot),"--id",result["id"]))
            assert draft["before"] == OLD and draft["after"] == NEW, draft
            call("memory-maintenance","apply","--dir",str(bot),"--id",result["id"],"--expect",draft["revision"])
            assert memory.read_text() == NEW
            print(f"real {args.agent}: private loopback maintenance draft, owner confirmation, protected={args.protect_control}")
        except subprocess.CalledProcessError as e:
            print(e.stdout,e.stderr)
            raise
        finally:
            server.shutdown()

if __name__=="__main__": main()
