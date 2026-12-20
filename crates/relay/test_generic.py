"""Run after cargo build. Uses a temporary SQLite queue and a fake bot."""
import hashlib, hmac, http.client, json, os, secrets, socket, subprocess, sys, tempfile, time
from pathlib import Path

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    fake = root / 'bot'
    fake.write_text("""#!/bin/sh
set -eu
test -z "${TEST_SECRET:-}"
test "$1 $2" = "bot wake"
while [ "$1" != "--event-data" ]; do shift; done
cp "$2" "$(dirname "$0")/received"
""")
    fake.chmod(0o700)
    route = dict(provider='generic', auth='generic-hmac', actions=['job.done'],
                 trigger='local', secretEnv='TEST_SECRET', botDir=tmp)
    config = root / 'config.json'
    config.write_text(json.dumps(dict(spool=str(root/'queue.db'), botinuum=str(fake),
                                      routes={'demo':route})))
    key = secrets.token_hex(32)
    env = dict(os.environ, TEST_SECRET=key)
    cmd = [sys.argv[1], '--config', str(config)]
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    server = subprocess.Popen(cmd+['serve','--port',str(port)], env=env)
    try:
        for i in range(100):
            try:
                socket.create_connection(('127.0.0.1',port),1).close()
                break
            except OSError:
                time.sleep(.02)
        event = dict(id='abc',event='job.done',data={'item':42})
        def send(obj=event, age=0, secret=key, route='demo'):
            ts = str(int(time.time()) - age)
            body = json.dumps(obj).encode()
            msg = f'v1.{route}.{ts}.'.encode()+body
            sig = hmac.new(secret.encode(),msg,hashlib.sha256).hexdigest()
            conn = http.client.HTTPConnection('127.0.0.1',port,timeout=4)
            conn.request('POST','/hooks/demo',body,{'Content-Type':'application/json',
                         'X-Botinuum-Timestamp':ts,'X-Botinuum-Signature':'sha256='+sig})
            res = conn.getresponse()
            result = res.status, json.load(res)['status']
            conn.close()
            return result
        assert send(secret='bad')[0] == 401
        assert send(route='other')[0] == 401
        assert send(age=360)[0] == send(age=-360)[0] == 401
        assert send(dict(event,prompt='override'))[0] == 400
        assert send(dict(event,event='other')) == (200,'ignored')
        assert send() == (202,'queued')
        assert send(age=1) == (200,'duplicate')
        subprocess.run(cmd+['worker'],check=True,env=env,timeout=10)
        assert json.loads((root/'received').read_text()) == dict(event,provider='generic')
        print('Generic webhook OK')
    finally:
        server.terminate()
        server.wait()
