"""Real Claude + Codex group conversation against loopback-only model doubles.

Uses fresh dedicated profiles and disposable data, never real credentials.
CI passes --protect-control to exercise both actual Landlock guards.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--protect-control", action="store_true")
    parser.add_argument("--claude-only", action="store_true", help="Use two real Claude bots when local Codex sandbox is unavailable; CI exercises mixed engines.")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    requests = []

    class Stub(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"{}")

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))))
            if self.path.startswith("/v1/messages"):
                bot = "beta" if "MISSION-beta" in json.dumps(body.get("system")) else "alpha"
                requests.append((bot, body))
                text = "ALPHA-PRIVATE-ACK" if "PRIVATE-MAIN-SENTINEL" in json.dumps(body.get("messages")) else f"{bot.upper()}-GROUP-ACK"
                content = {"type": "text", "text": text}
                reply = {"id": f"msg_{uuid.uuid4().hex}", "type": "message", "role": "assistant", "model":body["model"], "usage":{"input_tokens":20,"output_tokens":10}, "stop_reason":"end_turn", "stop_sequence":None, "content":[content]}
                if body.get("stream"):
                    events = [
                        {"type":"message_start","message":{**reply,"content":[],"stop_reason":None}},
                        {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},
                        {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}},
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
                requests.append(("beta",body))
                item = {"id":f"msg_{uuid.uuid4().hex}","type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"BETA-GROUP-ACK","annotations":[]}]}
                events = [
                    {"type":"response.output_item.added","item":{**item,"content":[]}},
                    {"type":"response.output_item.done","item":item},
                    {"type":"response.completed","response":{"id":f"resp_{uuid.uuid4().hex}","status":"completed","usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}},
                ]
                data = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode()
                ctype = "text/event-stream"
            else:
                data = b"{}"
                ctype = "application/json"
            self.send_response(200)
            self.send_header("Content-Type",ctype)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix="botinuum-group-") as temp, http.server.ThreadingHTTPServer(("127.0.0.1",0),Stub) as server:
        threading.Thread(target=server.serve_forever,daemon=True).start()
        try:
            root = Path(temp).resolve()
            home = root / "home"; home.mkdir()
            roster = root / "roster.json"
            endpoint = f"http://127.0.0.1:{server.server_port}"
            env = {"PATH":os.environ["PATH"],"HOME":str(home),"TERM":"xterm-256color","LANG":"C.UTF-8","NO_PROXY":"localhost,127.0.0.1","no_proxy":"localhost,127.0.0.1"}
            def call(*cmd):
                result = subprocess.run([binary,"bot",*map(str,cmd)],env=env,capture_output=True,text=True,timeout=120)
                assert result.returncode == 0, (cmd,result.stdout,result.stderr)
                return result.stdout
            def setup(name, agent):
                bot = root / name
                call("init","--dir",bot,"--id",name,"--agent",agent,"--profile","dedicated","--protect-control" if args.protect_control else "--no-protect-control")
                work = bot / "work" if args.protect_control else bot
                (work / "MEMORY.md").write_text(f"PRIVATE-{name.upper()}-MEMORY-SENTINEL")
                (bot / "SOUL.md").write_text(f"MISSION-{name}")
                profile = bot / "profile"
                if agent == "claude":
                    cfg = profile / ".claude"
                    (cfg / "settings.json").write_text(json.dumps({"env":{"ANTHROPIC_API_KEY":"fixture-key","ANTHROPIC_BASE_URL":endpoint,"DISABLE_TELEMETRY":"1","CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":"1","DISABLE_AUTOUPDATER":"1","ENABLE_TOOL_SEARCH":"false","NO_PROXY":"localhost,127.0.0.1","no_proxy":"localhost,127.0.0.1"}}))
                    initial = {"hasCompletedOnboarding":True,"numStartups":10,"theme":"dark","projects":{str(work):{"hasTrustDialogAccepted":True,"allowedTools":[],"hasCompletedProjectOnboarding":True}},"customApiKeyResponses":{"approved":["fixture-key"],"rejected":[]}}
                    for path in (profile / ".claude.json", cfg / ".claude.json"):
                        path.write_text(json.dumps(initial))
                else:
                    (profile / ".codex" / "config.toml").write_text(f'''model_provider = "mock"\nmodel = "gpt-5.3-codex"\n[model_providers.mock]\nname = "Botinuum local model double"\nbase_url = "{endpoint}/v1"\nwire_api = "responses"\n''')
                call("roster","--file",roster,"add","--dir",bot)
                return bot
            claude = setup("alpha", "claude")
            codex = setup("beta", "claude" if args.claude_only else "codex")
            call("run","--dir",claude,"--prompt","PRIVATE-MAIN-SENTINEL")
            private_id = json.loads((claude / "state.json").read_text())["session_id"]
            group = json.loads(call("group","create","--file",roster,"--id","review","--member","alpha","--member","beta","--json"))
            thread = group["members"][0]["thread"]
            req = str(uuid.uuid4())
            before = len(requests)
            first = json.loads(call("group","send","--file",roster,"--id","review","--request-id",req,"--recipient","alpha","--recipient","beta","--prompt","GROUP-PUBLIC-QUESTION","--json"))
            assert first["recipients"][0]["details"] == "ALPHA-GROUP-ACK", first
            assert first["recipients"][1]["details"] == "BETA-GROUP-ACK", first
            assert [r["status"] for r in first["recipients"]] == ["succeeded","succeeded"], first
            claude_id = json.loads((claude / "chats" / thread / "state.json").read_text())["session_id"]
            codex_id = json.loads((codex / "chats" / thread / "state.json").read_text())["session_id"]
            assert claude_id != private_id and claude_id != codex_id
            group_requests = requests[before:]
            assert {agent for agent, _ in group_requests} == {"alpha","beta"}, group_requests
            for agent, body in group_requests:
                serial = json.dumps(body)
                assert "GROUP-PUBLIC-QUESTION" in serial and "PRIVATE-MAIN-SENTINEL" not in serial, serial
                other_private = "PRIVATE-BETA-MEMORY-SENTINEL" if agent == "alpha" else "PRIVATE-ALPHA-MEMORY-SENTINEL"
                assert other_private not in serial, serial
            before = len(requests)
            same = json.loads(call("group","retry","--file",roster,"--id","review","--request-id",req,"--json"))
            assert same == first and len(requests) == before
            second = json.loads(call("group","send","--file",roster,"--id","review","--request-id",str(uuid.uuid4()),"--recipient","beta","--prompt","GROUP-FOLLOWUP","--json"))
            assert second["recipients"][0]["status"] == "succeeded", second
            assert json.loads((codex / "chats" / thread / "state.json").read_text())["session_id"] == codex_id
            assert json.loads((claude / "chats" / thread / "state.json").read_text())["session_id"] == claude_id
            new_requests = requests[before:]
            assert new_requests and all(agent == "beta" for agent, _ in new_requests), new_requests
            assert any(all(marker in json.dumps(body) for marker in ("ALPHA-GROUP-ACK","GROUP-FOLLOWUP","GROUP-PUBLIC-QUESTION")) for _,body in new_requests), new_requests
            assert all("PRIVATE-ALPHA-MEMORY-SENTINEL" not in json.dumps(body) and "PRIVATE-MAIN-SENTINEL" not in json.dumps(body) for _,body in new_requests)
            history = json.loads(call("group","history","--file",roster,"--id","review","--json"))
            assert history["turns"] == [first,second]
            print(f"real Claude + {'Claude' if args.claude_only else 'Codex'}: attributed group replies, independent native sessions, public context only, duplicate retry no extra model call, protected={args.protect_control}")
        finally:
            server.shutdown()


if __name__ == "__main__":
    main()
