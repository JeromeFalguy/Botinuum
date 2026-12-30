"""Real Claude + Codex group via the actual authenticated Rust HTTP console.
Only disposable dedicated profiles and loopback model doubles, no accounts.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import urllib.error
import urllib.request
import uuid


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    p.add_argument("--protect-control", action="store_true")
    p.add_argument("--claude-only", action="store_true", help="local fallback when nested Codex sandbox is unavailable")
    args = p.parse_args()
    binary = args.binary.resolve(strict=True)
    calls = {"revue": [], "homelab": []}

    class Stub(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"{}")
        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
            if self.path.startswith("/v1/messages"):
                key = "homelab" if "PRIVATE-homelab-MISSION" in json.dumps(body) else "revue"
                calls[key].append(body)
                answer = "HOMELAB-LOCAL-GROUP-ACK" if key == "homelab" else "REVUE-LOCAL-GROUP-ACK"
                reply = {"id":f"msg_group_{len(calls[key])}","type":"message","role":"assistant","model":body["model"],"usage":{"input_tokens":20,"output_tokens":10},"stop_reason":"end_turn","stop_sequence":None,"content":[{"type":"text","text":answer}]}
                if body.get("stream"):
                    events = [
                        {"type":"message_start","message":{**reply,"content":[],"stop_reason":None}},
                        {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}},
                        {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":answer}},
                        {"type":"content_block_stop","index":0},
                        {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":None},"usage":{"output_tokens":10}},
                        {"type":"message_stop"},
                    ]
                    data = "".join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()
                    ctype = "text/event-stream"
                else:
                    data = json.dumps(reply).encode(); ctype = "application/json"
            elif self.path.endswith("/responses"):
                calls["homelab"].append(body)
                answer = "HOMELAB-LOCAL-GROUP-ACK"
                item = {"id":f"msg_group_{len(calls['homelab'])}","type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":answer,"annotations":[]}]}
                events = [
                    {"type":"response.output_item.added","item":{**item,"content":[]}},
                    {"type":"response.output_item.done","item":item},
                    {"type":"response.completed","response":{"id":f"resp_group_{len(calls['homelab'])}","status":"completed","usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}},
                ]
                data = "".join(f"data: {json.dumps(e)}\n\n" for e in events).encode(); ctype = "text/event-stream"
            else:
                data = b"{}"; ctype = "application/json"
            self.send_response(200)
            self.send_header("Content-Type",ctype)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    with tempfile.TemporaryDirectory(prefix="botinuum-group-native-") as temp, http.server.ThreadingHTTPServer(("127.0.0.1",0),Stub) as model:
        threading.Thread(target=model.serve_forever,daemon=True).start()
        root = Path(temp).resolve()
        home = root / "home"; home.mkdir()
        roster = root / "roster.json"
        env = {"PATH":os.environ["PATH"],"HOME":str(home),"TERM":"xterm-256color","LANG":"C.UTF-8","NO_PROXY":"localhost,127.0.0.1","no_proxy":"localhost,127.0.0.1"}
        endpoint = f"http://127.0.0.1:{model.server_port}"
        def call(*cmd):
            result = subprocess.run([binary,"bot",*map(str,cmd)],env=env,timeout=60,text=True,capture_output=True)
            assert result.returncode == 0, (cmd,result.stdout,result.stderr)
            if args.protect_control and cmd[0]=="run":
                assert "Landlock" in result.stderr, result.stderr
            return result.stdout
        def setup(name,agent):
            bot = root / name
            call("init","--dir",bot,"--id",name,"--agent",agent,"--profile","dedicated","--protect-control" if args.protect_control else "--no-protect-control")
            work = bot / "work" if args.protect_control else bot
            profile = bot / "profile"
            (bot / "SOUL.md").write_text(f"PRIVATE-{name}-MISSION")
            (work / "MEMORY.md").write_text(f"PRIVATE-{name}-MEMORY")
            if agent=="claude":
                cfg = profile / ".claude"
                (cfg / "settings.json").write_text(json.dumps({"env":{"ANTHROPIC_API_KEY":"test-only","ANTHROPIC_BASE_URL":endpoint,"DISABLE_TELEMETRY":"1","CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC":"1","DISABLE_AUTOUPDATER":"1","ENABLE_TOOL_SEARCH":"false","NO_PROXY":"localhost,127.0.0.1","no_proxy":"localhost,127.0.0.1"}}))
                initial={"hasCompletedOnboarding":True,"numStartups":10,"theme":"dark","projects":{str(work):{"hasTrustDialogAccepted":True,"allowedTools":[],"hasCompletedProjectOnboarding":True}},"customApiKeyResponses":{"approved":["test-only"],"rejected":[]}}
                for path in (profile/".claude.json",cfg/".claude.json"): path.write_text(json.dumps(initial))
            else:
                project_config=''.join(f'[projects.{json.dumps(str(path))}]\ntrust_level = "trusted"\n' for path in dict.fromkeys([bot,work]))
                (profile/".codex"/"config.toml").write_text(f'''model_provider = "mock"\nmodel = "gpt-5.3-codex"\ncheck_for_update_on_startup = false\n[analytics]\nenabled = false\n[model_providers.mock]\nname = "Botinuum local model double"\nbase_url = "{endpoint}/v1"\nwire_api = "responses"\n{project_config}''')
            call("run","--dir",bot,"--prompt",f"PRIVATE-{name}-CHAT")
            initial_id=json.loads(call("status","--dir",bot,"--json"))["session_id"]
            call("roster","--file",roster,"add","--dir",bot)
            return bot,initial_id
        web = None
        try:
            alpha,alpha_main=setup("revue","claude")
            beta,beta_main=setup("homelab","claude" if args.claude_only else "codex")
            main_counts={k:len(v) for k,v in calls.items()}
            assert all(main_counts.values())
            web=subprocess.Popen([binary,"bot","web","--file",roster,"--port","0"],env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
            base=web.stdout.readline().strip().split()[-1]; token=web.stdout.readline().strip().split()[-1]
            assert base.startswith("http://127.0.0.1:") and len(token)==64
            opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
            def api(path,body=None,authenticated=True):
                headers={"Origin":base}
                if authenticated: headers["Authorization"]=f"Bearer {token}"
                if body is not None: headers["Content-Type"]="application/json"
                request=urllib.request.Request(base+path,data=None if body is None else json.dumps(body).encode(),headers=headers)
                with opener.open(request,timeout=90) as res: return json.load(res)
            try:
                api("/api/roster",authenticated=False)
                raise AssertionError("Unauthenticated read permitted")
            except urllib.error.HTTPError as error:
                assert error.code==401
            group=api("/api/group/create",{"id":"ops","members":["revue","homelab"]})
            threads={m["bot"]:m["thread"] for m in group["members"]}
            first={"prompt":"SHARED-GROUP-FIRST","recipients":["revue","homelab"],"request_id":str(uuid.uuid4())}
            response=api("/api/group/ops/send",first)
            assert all(row["status"]=="succeeded" for row in response["recipients"]),response
            replies={row["bot"]:row["details"] for row in response["recipients"]}
            assert "REVUE-LOCAL-GROUP-ACK" in replies["revue"] and "HOMELAB-LOCAL-GROUP-ACK" in replies["homelab"], replies
            def ids(bot):
                return {t["name"]:t["session_id"] for t in api(f"/api/bot/{bot}")["threads"]}
            a,b=ids("revue"),ids("homelab")
            assert a["main"]==alpha_main and b["main"]==beta_main
            assert a[threads["revue"]] and a[threads["revue"]]!=alpha_main and b[threads["homelab"]] and b[threads["homelab"]]!=beta_main
            counts={k:len(v) for k,v in calls.items()}
            assert all(counts[k]>main_counts[k] for k in counts)
            # Stable HTTP request identity: no second native/model turn.
            duplicate=api("/api/group/ops/send",first)
            assert duplicate["id"]==response["id"] and {k:len(v) for k,v in calls.items()}==counts
            second=api("/api/group/ops/send",{"prompt":"SHARED-GROUP-SECOND","recipients":["revue"],"request_id":str(uuid.uuid4())})
            assert len(second["recipients"])==1 and second["recipients"][0]["bot"]=="revue" and second["recipients"][0]["status"]=="succeeded",second
            assert len(calls["homelab"])==counts["homelab"] and len(calls["revue"])>counts["revue"]
            assert ids("revue")[threads["revue"]]==a[threads["revue"]]
            assert "HOMELAB-LOCAL-GROUP-ACK" in json.dumps(calls["revue"][counts["revue"]:])
            for provider,other,own in [("revue","homelab","revue"),("homelab","revue","homelab")]:
                for body in calls[provider][main_counts[provider]:]:
                    serial=json.dumps(body)
                    assert f"PRIVATE-{other}-MEMORY" not in serial and f"PRIVATE-{other}-MISSION" not in serial and f"PRIVATE-{other}-CHAT" not in serial
                    assert f"PRIVATE-{own}-CHAT" not in serial, "Private main thread leaked into group session"
            history=api("/api/group/ops")
            assert history["total_turns"]==2 and len(history["turns"])==2
            print(f"real Claude + {'Claude' if args.claude_only else 'Codex'} group via authenticated Rust HTTP: separate native IDs, attributable replies, stable retry and selected recipient, protected={args.protect_control}")
        finally:
            if web is not None:
                web.terminate()
                try: out,err=web.communicate(timeout=10)
                except subprocess.TimeoutExpired: web.kill();out,err=web.communicate()
                if args.protect_control:
                    assert "Landlock" in err,err
            model.shutdown()

if __name__=="__main__": main()
