"""End-to-end browser test of the real Rust console, with disposable synthetic data.

Usage: python3 tests/web_browser_smoke.py target/debug/botinuum --screenshots /tmp/previews
Requires Python Playwright and its Chromium browser (or BOTINUUM_TEST_CHROMIUM).
The local fake Claude executable is never connected to a model or another host.
"""
import argparse
import json
import os
import re
import subprocess
import tempfile
import time
import uuid
from pathlib import Path
from playwright.sync_api import sync_playwright

ENGINE = r'''#!/bin/sh
set -eu
[ "$1" != --version ] || { echo 2.1.353; exit; }
mode=
id=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --print|--strict-mcp-config) shift ;;
    --resume|--session-id) mode=$1; id=$2; shift 2 ;;
    --output-format|--system-prompt-snapshot|--append-system-prompt-file|--system-prompt-file|--mcp-config|--allowedTools|--permission-mode|--setting-sources|--settings) shift 2 ;;
    *) exit 99 ;;
  esac
done
mkdir -p "$CLAUDE_CONFIG_DIR/projects/test"
touch "$CLAUDE_CONFIG_DIR/projects/test/$id.jsonl"
[ "$mode" != --resume ] || test -f "transcript-$id"
message=$(cat)
printf '%s\n' "$message" >> "transcript-$id"
case "$message" in
  "Prépare les deux revues prioritaires du matin.")
    result='Deux demandes de fusion fictives sont prêtes.\n\n• #42 — évolution du contrat API : vérifier la compatibilité.\n• #57 — correction du cache : examiner le scénario de concurrence.' ;;
  "Peux-tu ouvrir un item pour le second point ?")
    result='L’item de test est prêt. Il reste à examiner les tests de concurrence avant validation.' ;;
  *) result='Rapport fictif reçu. Aucun service externe sollicité.' ;;
esac
printf '{"type":"result","is_error":false,"session_id":"%s","result":"%s"}\n' "$id" "$result"
'''

class Fixture:
    def __init__(self, binary, root):
        self.binary=binary;self.root=root
        self.db=root/'items.sqlite';self.roster=root/'roster.json'
        self.env=os.environ.copy();self.env.update(HOME=str(root),CLAUDE_CONFIG_DIR=str(root/'.claude'),PATH=str(root)+os.pathsep+self.env.get('PATH',''))
        script=root/'claude';script.write_text(ENGINE);script.chmod(0o700)
    def cli(self,*args):
        result=subprocess.run([self.binary,'--db',str(self.db),*map(str,args)],env=self.env,capture_output=True,text=True,timeout=30)
        assert result.returncode==0,(args,result.stdout,result.stderr)
        return result.stdout.strip()
    def bot(self,bot,*args):
        return self.cli('bot',*args,'--dir',self.root/bot)
    def roster_cmd(self,*args):
        return self.cli('bot','roster','--file',self.roster,*args)
    def group_cmd(self,*args):
        return self.cli('bot','group',*args,'--file',self.roster)
    def prepare(self):
        config=[('revue','Priorise les demandes de fusion et prépare les points de revue.','Développement',True),('homelab','Surveille les services et prépare les rapports d’incident.','Infrastructure',True),('veille','Résume les évolutions utiles de l’écosystème Rust.','Développement',False)]
        for bot,mission,folder,favorite in config:
            self.bot(bot,'init','--id',bot,'--no-protect-control','--profile','dedicated' if bot == 'homelab' else 'shared')
            (self.root/bot/'SOUL.md').write_text(mission+'\n')
            self.roster_cmd('add','--dir',self.root/bot)
            self.roster_cmd('folder','--bot',bot,'--name',folder)
            self.roster_cmd('favorite','--bot',bot,'--value',str(favorite).lower())
        before = "# Mémoire\n\nVérifier la contrainte d’origine.\n"
        after = "# Mémoire\n\nVérifier la contrainte réorganisée.\n"
        (self.root/'homelab'/'MEMORY.md').write_text(before)
        proposals = self.root/'homelab'/'memory-proposals'
        proposals.mkdir(mode=0o700)
        proposal_id = str(uuid.uuid4())
        (proposals/f'{proposal_id}.json').write_text(json.dumps({
            'id': proposal_id, 'bot_id': 'homelab', 'created_at_unix': int(time.time()),
            'base': before, 'candidate': after, 'status': 'pending',
        }))
        self.bot('revue','chat','send','--prompt','Prépare les deux revues prioritaires du matin.','--json')
        self.bot('revue','chat','send','--prompt','Peux-tu ouvrir un item pour le second point ?','--json')
        task=json.loads(self.cli('--bot','revue','add','--key','contract','--title','Vérifier le contrat API','--json'))
        self.cli('--bot','revue','add','--key','concurrence','--title','Examiner les tests de concurrence','--json')
        done=json.loads(self.cli('--bot','revue','add','--key','logs','--title','Relire le correctif de logs','--json'))
        self.cli('--bot','revue','done',done['id'],'--json')
        self.bot('revue','task','ask','--item',task['id'],'--text','Le changement de contrat est-il volontaire ?','--context','Le champ de réponse public devient facultatif.')
        self.group_cmd('create','--id','equipe-technique','--member','revue','--member','homelab','--json')
        self.group_cmd('send','--id','equipe-technique','--recipient','revue','--recipient','homelab','--request-id',uuid.uuid4(),'--prompt','Quel est le point important de la matinée ?','--json')
    def server(self):
        return subprocess.Popen([self.binary,'--db',str(self.db),'bot','web','--file',str(self.roster),'--port','0'],env=self.env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,text=True)

def wait_for_text(page,text,timeout=12000):
    deadline=time.monotonic()+timeout/1000
    while time.monotonic()<deadline:
        if page.get_by_text(text,exact=True).count(): return
        page.get_by_role('button',name='Actualiser').click()
        page.wait_for_timeout(350)
    page.get_by_text(text,exact=True).wait_for(timeout=1000)

def main():
    p=argparse.ArgumentParser();p.add_argument('binary',type=Path);p.add_argument('--screenshots',type=Path);args=p.parse_args()
    binary=str(args.binary.resolve())
    if args.screenshots: args.screenshots.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='botinuum-web-fiction-') as name:
        f=Fixture(binary,Path(name));f.prepare();server=f.server()
        try:
            address=server.stdout.readline();secret=server.stdout.readline()
            url=re.search(r'http://127\.0\.0\.1:\d+',address)[0]
            token=re.search(r'[a-f0-9]{64}',secret)[0]
            with sync_playwright() as pw:
                browser=pw.chromium.launch(executable_path=os.environ.get('BOTINUUM_TEST_CHROMIUM'),args=['--no-sandbox'])
                desktop=browser.new_page(viewport={'width':1440,'height':900},device_scale_factor=1)
                desktop.set_default_timeout(12000)
                failures=[];desktop.on('pageerror',lambda e: failures.append(str(e)))
                desktop.goto(url);desktop.get_by_label("Jeton d'accès").fill('incorrect');desktop.get_by_role('button',name='Ouvrir la console').click();desktop.get_by_text('Jeton invalide ou session expirée.').wait_for()
                desktop.get_by_label("Jeton d'accès").fill(token);desktop.get_by_role('button',name='Ouvrir la console').click();desktop.get_by_role('heading',name='Vue d’ensemble',exact=True).wait_for()
                if args.screenshots: desktop.screenshot(path=args.screenshots/'botinuum-dashboard.png')
                desktop.locator('#roster-nav').get_by_role('button',name='revue').first.click();desktop.get_by_role('heading',name='Conversation',exact=True).wait_for()
                if args.screenshots: desktop.screenshot(path=args.screenshots/'botinuum-desktop.png')
                # Actual pending decision, prior to mutation.
                desktop.get_by_role('button',name='Décisions').first.click();desktop.get_by_role('heading',name='Boîte de décisions').wait_for()
                if args.screenshots: desktop.screenshot(path=args.screenshots/'botinuum-decisions.png')
                desktop.locator('.decision').filter(has_text='Entretien mémoire').get_by_role('button',name='Examiner').click()
                desktop.get_by_role('heading',name='Mémoire proposée').wait_for()
                assert desktop.locator('#modal-content pre').all_text_contents() == [
                    "# Mémoire\n\nVérifier la contrainte d’origine.\n",
                    "# Mémoire\n\nVérifier la contrainte réorganisée.\n",
                ]
                assert desktop.get_by_role('button',name='Confirmer',exact=True).is_enabled()
                desktop.keyboard.press('Escape')
                # Capture a mobile view before changing fixture state.
                mobile=browser.new_page(viewport={'width':390,'height':844},device_scale_factor=1,is_mobile=True,has_touch=True)
                mobile.goto(url);mobile.get_by_label("Jeton d'accès").fill(token);mobile.get_by_role('button',name='Ouvrir la console').click();mobile.get_by_role('heading',name='Vue d’ensemble').wait_for();mobile.get_by_role('button',name='Ouvrir le menu').click();mobile.locator('#roster-nav').get_by_role('button',name='revue').first.click();mobile.get_by_role('heading',name='Conversation',exact=True).wait_for();assert mobile.evaluate('document.documentElement.scrollWidth <= window.innerWidth');mobile.wait_for_function("getComputedStyle(document.getElementById('sidebar')).visibility === 'hidden'")
                if args.screenshots: mobile.screenshot(path=args.screenshots/'botinuum-mobile.png')
                mobile.close()
                # Resolve the actual durable question with its real revision.
                desktop.locator('.decision').filter(has_text='Le changement de contrat est-il volontaire ?').get_by_role('button',name='Examiner').click();desktop.get_by_label('Votre réponse').fill('Oui, vérifier les consommateurs.');desktop.get_by_role('button',name='Répondre et reprendre').click();desktop.get_by_text('Décision confirmée.').wait_for()
                desktop.get_by_role('searchbox').fill('contrat');desktop.get_by_role('button',name='Lancer la recherche').click();desktop.get_by_text('Vérifier le contrat API',exact=False).first.wait_for()
                desktop.locator('#roster-nav').get_by_role('button',name='revue').first.click();desktop.get_by_label('Votre message').fill('<img src=x onerror=alert(1)>');desktop.get_by_role('button',name='Envoyer').click();desktop.get_by_text('Message accepté dans la file.').wait_for();wait_for_text(desktop,'<img src=x onerror=alert(1)>');assert not desktop.locator('.message img').count()
                # Verify queue persistence and native session reuse on another actual CLI process.
                deadline=time.monotonic()+12
                while time.monotonic()<deadline:
                    records=json.loads(f.bot('revue','chat','queue','--json'))
                    if any(r['prompt']=='<img src=x onerror=alert(1)>' and r['status']=='succeeded' for r in records): break
                    time.sleep(.15)
                else: raise AssertionError('The real queue did not finish the browser message.')
                desktop.locator('#roster-nav').get_by_role('button',name='equipe-technique').click();desktop.get_by_role('heading',name='Conversation du groupe').wait_for();desktop.get_by_text('Quel est le point important de la matinée ?',exact=True).wait_for()
                desktop.get_by_label('revue',exact=True).uncheck();desktop.get_by_label('Message au groupe').fill('État des services ?');desktop.get_by_role('button',name='Envoyer').click();desktop.get_by_text('Message accepté dans la file.').wait_for()
                desktop.get_by_role('button',name='Vue d’ensemble',exact=True).click();desktop.get_by_role('button',name='Nouveau groupe').click();desktop.get_by_label('Identifiant du groupe').fill('test-groupe');desktop.get_by_label('revue',exact=True).check();desktop.get_by_label('veille',exact=True).check();desktop.get_by_role('button',name='Créer le groupe').click();desktop.get_by_text('Groupe créé.').wait_for();desktop.get_by_role('heading',name='test-groupe',exact=True).wait_for()
                # Recover a real group delivery waiting before enqueue: an archived
                # group thread refuses dispatch until the owner reopens it.
                group=json.loads(f.group_cmd('history','--id','equipe-technique','--json'))
                thread=next(m['thread'] for m in group['members'] if m['bot']=='revue')
                f.bot('revue','chat','archive','--thread',thread)
                recovery_id=str(uuid.uuid4())
                waiting=json.loads(f.group_cmd('send','--id','equipe-technique','--recipient','revue','--prompt','Reprise de distribution fictive','--request-id',recovery_id,'--json'))
                assert waiting['recipients'][0]['status']=='waiting',waiting
                desktop.locator('#roster-nav').get_by_role('button',name='equipe-technique').click();desktop.get_by_role('heading',name='Conversation du groupe').wait_for()
                desktop.get_by_role('button',name='Reprendre la distribution').wait_for()
                f.bot('revue','chat','reopen','--thread',thread)
                desktop.get_by_role('button',name='Reprendre la distribution').click()
                desktop.get_by_text('Reprise demandée.',exact=False).wait_for()
                recovered=json.loads(f.group_cmd('show','--id','equipe-technique','--request-id',recovery_id,'--json'))
                assert recovered['recipients'][0]['status']=='succeeded',recovered
                # A search result outside the bounded list remains openable;
                # a missing registered bot is an explicit warning, not a global failure.
                for n in range(105): f.cli('--bot','revue','add','--key',f'filler-{n}','--title',f'Filler {n}','--json')
                outside=json.loads(f.cli('--bot','revue','add','--key','beyond-page','--title','Hors des cent tâches','--json'))['id']
                (f.root/'veille').rename(f.root/'veille-removed')
                desktop.get_by_role('searchbox').fill('Hors des cent tâches');desktop.get_by_role('button',name='Lancer la recherche').click()
                desktop.get_by_text(f'#{outside} · Hors des cent tâches',exact=True).wait_for()
                desktop.get_by_text('Recherche partielle',exact=True).wait_for()
                desktop.get_by_role('button',name='Ouvrir',exact=True).click()
                desktop.locator('.selected-item').get_by_text(f'#{outside} · Hors des cent tâches',exact=True).wait_for()
                desktop.get_by_role('button',name='Déconnexion').click();desktop.get_by_label("Jeton d'accès").wait_for();assert not desktop.evaluate('sessionStorage.length || localStorage.length');assert not failures,failures
                browser.close()
        finally:
            server.terminate()
            try:server.wait(timeout=10)
            except subprocess.TimeoutExpired:server.kill();server.wait()
    print('Real Rust console browser smoke: login/logout, persisted conversation, decision, search, group and mobile constraints OK (fake local engine).')

if __name__=='__main__': main()
