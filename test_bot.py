import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

CLI=Path(__file__).with_name("botinuum").resolve()
HOST="gitlab.example.test"
TODOS="todos?state=pending&type=MergeRequest&per_page=100"


def todo(i, *, action="review_requested", labels=None, draft=False, state="opened"):
    u=f"https://{HOST}/team/app/-/merge_requests/{i}"
    return {"id":i+30,"state":"pending","target_type":"MergeRequest","action_name":action,
            "target_url":u,"created_at":f"2026-01-{i:02}T00:00:00Z",
            "target":{"iid":i,"target_project_id":23,"title":f"MR {i}", "state":state,
                      "web_url":u,"draft":draft,"labels":labels or []}}


class CLIFlow(unittest.TestCase):
    def setUp(self):
        self.home=tempfile.TemporaryDirectory()
        self.addCleanup(self.home.cleanup)
        self.root=Path(self.home.name)
        self.db=self.root/"data.sqlite"
        self.env=dict(os.environ,PATH=str(self.root)+os.pathsep+os.environ.get("PATH",""),
                      TEST_GLAB_ROOT=str(self.root))
        fake=self.root/"glab"
        fake.write_text("#!"+sys.executable+"\n"+"""import json, os, sys
from pathlib import Path
r=Path(os.environ["TEST_GLAB_ROOT"])
a=sys.argv[1:]
assert a[:5]==["api","--hostname","gitlab.example.test","--method","GET"],a
with (r/"calls").open("a") as f: f.write(a[-1]+"\\n")
v=json.loads((r/"fixtures.json").read_text())[a[-1]]
if isinstance(v,dict) and v.get("fail"): raise SystemExit(1)
print(json.dumps(v))
""")
        fake.chmod(0o700)

    def cli(self,*args,ok=True):
        p=subprocess.run([sys.executable,str(CLI),"--db",str(self.db),*args],env=self.env,
                         capture_output=True,text=True,timeout=10)
        self.assertEqual(p.returncode,0 if ok else 1,p.stdout+p.stderr)
        return p.stdout if ok else p.stderr

    def rows(self,*args):
        return json.loads(self.cli("list","--json",*args))

    def fixture(self):
        d={TODOS:[todo(i) for i in range(1,8)]+[todo(7,labels=["security"]),
            todo(8,labels=["urgent"],draft=True),todo(9,state="merged"),
            {"state":"pending","target_type":"Issue"}]}
        for i in range(1,8):
            path=f"projects/23/merge_requests/{i}"
            d[path]={"state":"opened","sha":f"revision-{i}","head_pipeline":{"status":"manual"}}
            d[path+"/diffs?per_page=100"]=[{"new_path":"doc.md","diff":"don’t store"},
                                           {"new_path":"db/migration.sql","diff":"private diff"}]
        (self.root/"fixtures.json").write_text(json.dumps(d))
        return d

    def test_fill_five_priority_close_refill_and_no_duplicates(self):
        self.fixture()
        self.assertIn("5 item",self.cli("gitlab-prepare","--host",HOST))
        r=self.rows()
        self.assertEqual([x["title"] for x in r],["MR 7","MR 1","MR 2","MR 3","MR 4"])
        self.assertIn("manual",self.cli("show",str(r[0]["id"])))
        self.assertIn("db/migration.sql",r[0]["notes"])
        self.assertNotIn("private diff",r[0]["notes"])
        self.assertIn("0 item",self.cli("gitlab-prepare","--host",HOST))
        self.cli("done",str(r[0]["id"]))
        self.assertIn("1 item",self.cli("gitlab-prepare","--host",HOST))
        self.assertEqual(len(self.rows()),5)
        self.assertEqual(self.rows("--state","done")[0]["title"],"MR 7")
        self.assertEqual(stat.S_IMODE(self.db.stat().st_mode),0o600)
        self.assertNotIn("projects/23/merge_requests/8",(self.root/"calls").read_text())

    def test_fail_without_partial_queue(self):
        d=self.fixture()
        d["projects/23/merge_requests/2"]={"fail":True}
        (self.root/"fixtures.json").write_text(json.dumps(d))
        self.assertIn("Lecture GitLab impossible",self.cli("gitlab-prepare","--host",HOST,ok=False))
        self.assertEqual(self.rows(),[])

    def test_generic_items_are_scoped_and_brief_does_not_close(self):
        self.cli("add","--key","ticket","--title","Relire spécification")
        (self.root/"brief").write_text("Vérifier le contrat.")
        self.cli("brief","1","--file",str(self.root/"brief"))
        self.assertIn("Vérifier le contrat.",self.cli("show","1"))
        self.assertEqual(self.rows()[0]["state"],"todo")
        self.assertEqual(self.cli("--bot","autre","list"),"Aucun item.\n")
        self.cli("done","1")
        self.cli("brief","1","--file",str(self.root/"brief"),ok=False)
        self.cli("add","--key","ticket","--title","Autre titre")
        self.assertEqual(len(self.rows("--state","done")),1)
        self.cli("reopen","1")
        self.assertEqual(self.rows()[0]["title"],"Relire spécification")

    def test_never_follow_untrusted_target_url(self):
        d=self.fixture()
        d[TODOS]=[todo(1)]
        d[TODOS][0]["target"]["web_url"]="https://unrelated.example/-/merge_requests/1"
        (self.root/"fixtures.json").write_text(json.dumps(d))
        self.assertIn("0 item",self.cli("gitlab-prepare","--host",HOST))
        self.assertEqual((self.root/"calls").read_text().splitlines(),[TODOS])


if __name__=="__main__":
    unittest.main()
