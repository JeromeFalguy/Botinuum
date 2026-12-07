from datetime import datetime, timezone, timedelta
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
import unittest

CLI = Path(__file__).with_name("botinuum").resolve()


class CLIFlow(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.root = Path(d.name)
        self.db = self.root / "items.sqlite"
        self.env = dict(os.environ, BOTINUUM_BOT="reader")

    def command(self, *args, error=0):
        p = subprocess.run([sys.executable,str(CLI),"--db",str(self.db),*args],
                           env=self.env,capture_output=True,text=True,timeout=10)
        self.assertEqual(p.returncode,error,p.stderr)
        return p.stdout if not error else p.stderr

    def j(self, *args):
        return json.loads(self.command(*args,"--json"))

    def add(self, key, name=None):
        opts = ["--bot",name] if name else []
        return self.j(*opts,"add","--key",key,"--title",key)

    def backdate(self, item, days, *, created=False):
        stamp = (datetime.now(timezone.utc)-timedelta(days=days)).isoformat()
        with sqlite3.connect(self.db) as db:
            col = "created" if created else "completed"
            db.execute(f"UPDATE items SET {col}=? WHERE id=?",(stamp,item))

    def test_create_idempotently_and_isolate_lists(self):
        a = self.add("same")
        self.assertTrue(a["created"])
        self.assertEqual(self.add("same"), {"id":a["id"],"created":False})
        b = self.add("same","other")
        self.assertNotEqual(a["id"],b["id"])
        self.assertEqual([x["id"] for x in self.j("list")],[a["id"]])
        self.assertEqual([x["id"] for x in self.j("--bot","other","list")],[b["id"]])
        self.command("--bot","other","done",str(a["id"]),error=1)

    def test_notes_and_state_roundtrip(self):
        a = str(self.add("item")["id"])
        note = self.root/"note.md"
        note.write_text("À vérifier.",encoding="utf-8")
        self.assertEqual(self.j("note",a,"--file",str(note))["state"],"todo")
        self.assertEqual(self.j("show",a)["brief"],"À vérifier.")
        self.assertEqual(self.j("done",a)["state"],"done")
        old = self.j("show",a)["completed"]
        self.j("done",a)
        self.assertEqual(self.j("show",a)["completed"],old)
        self.assertFalse(self.add("item")["created"])
        self.command("note",a,"--file",str(note),error=1)
        self.assertEqual(self.j("reopen",a)["state"],"todo")
        self.assertIsNone(self.j("show",a)["completed"])

    def test_retention_uses_completion_and_is_scoped_dry_run_first(self):
        active=self.add("ancien mais actif")["id"]
        recent=self.add("fini récemment")["id"]
        reopened=self.add("rouvert")["id"]
        other=self.add("autre bot","other")["id"]
        expired=self.add("ancien terminé")["id"]
        self.backdate(active,80,created=True)
        self.backdate(recent,80,created=True)
        for id in (recent,reopened,expired):
            self.j("done",str(id))
        self.j("--bot","other","done",str(other))
        for id in (reopened,other,expired):
            self.backdate(id,45)
        self.j("reopen",str(reopened))
        self.j("done",str(reopened))
        preview=self.j("prune","--days","30")
        self.assertEqual(preview,{"eligible":1,"deleted":0,"ids":[expired],"dry_run":True})
        self.assertEqual(len(self.j("list","--state","all")),4)
        actual=self.j("prune","--days","30","--apply")
        self.assertEqual(actual,{"eligible":1,"deleted":1,"ids":[expired],"dry_run":False})
        self.assertEqual({x["id"] for x in self.j("list","--state","all")},{active,recent,reopened})
        self.assertEqual(self.j("--bot","other","list","--state","done")[0]["id"],other)
        self.assertEqual(self.j("prune","--days","30","--apply")["deleted"],0)
        self.assertGreater(self.add("nouveau")["id"],expired)

    def test_legacy_db_is_read_without_erasing_data(self):
        with sqlite3.connect(self.db) as db:
            db.executescript("""CREATE TABLE items(
               id INTEGER PRIMARY KEY, bot TEXT NOT NULL, item_key TEXT NOT NULL, title TEXT NOT NULL,
               url TEXT NOT NULL, priority INTEGER NOT NULL, notes TEXT NOT NULL, revision TEXT NOT NULL,
               state TEXT NOT NULL DEFAULT 'todo' CHECK(state IN ('todo','done')),
               created TEXT NOT NULL, completed TEXT, brief TEXT NOT NULL DEFAULT '', UNIQUE(bot,item_key));
               INSERT INTO items VALUES(4,'review-gitlab','legacy','Ancien item','',10,'notes','abc',
                'done','2021-01-01T00:00:00+00:00','2021-01-02T00:00:00+00:00','ancien brief');""")
        v=self.j("--bot","review-gitlab","show","4")
        self.assertEqual((v["state"],v["brief"],v["revision"]),("done","ancien brief","abc"))
        self.assertEqual(self.j("--bot","review-gitlab","prune","--days","30")["ids"],[4])
        self.assertEqual(len(self.j("--bot","review-gitlab","list","--state","done")),1)

    def test_context_is_scoped_and_does_not_read_or_create_database(self):
        help_text=self.command("--bot","my-bot","context")
        self.assertIn(f"--db {self.db} --bot my-bot list --json",help_text)
        self.assertIn("--bot my-bot add --key",help_text)
        self.assertFalse(self.db.exists())
        self.add("data-not-for-prompt")
        self.assertNotIn("data-not-for-prompt",self.command("context"))

    def test_invalid_retention_and_integration_not_available(self):
        self.command("prune","--days","0",error=2)
        self.command("prune","--apply",error=2)
        self.command("gitlab-prepare","--host","example.invalid",error=2)


if __name__ == "__main__":
    unittest.main()
