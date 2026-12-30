"""Visual and interaction smoke for the static console using a fictitious API.

Runs without credentials, models or network; requires local Chromium and Python Playwright.
The real Rust HTTP server and integration tests verify authorization and persistence separately.
"""
import argparse
import json
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread
from urllib.parse import urlparse
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1] / 'src/bot/web'
SECRET = 'local-test-token'
BOTS = [
    dict(id='revue', name='Revue de code', mission='Priorise les demandes de fusion et prépare les points de revue.', agent='claude', favorite=True, folder='Développement', paused=False, status='idle'),
    dict(id='homelab', name='Homelab', mission='Surveille les services et prépare les rapports d’incident.', agent='codex', favorite=True, folder='Infrastructure', paused=False, status='running'),
    dict(id='veille', name='Veille technique', mission='Résume les évolutions utiles de l’écosystème Rust.', agent='claude', favorite=False, folder='Développement', paused=True, status='paused'),
]
GROUPS = [dict(id='ops', name='Équipe technique', favorite=False, folder='Infrastructure', members=[dict(bot='revue',thread='groupe-ops'),dict(bot='homelab',thread='groupe-ops')])]
GROUP_TURNS = [dict(id='group-turn',prompt='Quel est le point important de la matinée ?',created_at_unix=1798606220,recipients=[dict(bot='revue',thread='groupe-ops',status='succeeded',details='Deux revues sont prêtes.'),dict(bot='homelab',thread='groupe-ops',status='succeeded',details='Tous les services de test répondent.')])]
for status in ('waiting','unavailable','queued','failed','interrupted','running'):
    GROUP_TURNS.append(dict(id='turn-'+status,prompt='Tour '+status,created_at_unix=1798606220,recipients=[dict(bot='revue',thread='groupe-ops',status=status,error='État simulé')]))
QUEUE = [dict(id='q1',thread='main',prompt='Prépare les deux revues prioritaires du matin.',status='succeeded',details='Deux demandes de fusion fictives sont prêtes.\n\n• #42 — évolution du contrat API : vérifier la compatibilité.\n• #57 — correction du cache : examiner le scénario de concurrence.',queued_at_unix=1798606200,finished_at_unix=1798606220),dict(id='q2',thread='main',prompt='Peux-tu ouvrir un item pour le second point ?',status='succeeded',details='Item #18 créé dans la todo. Il reste à examiner les tests de concurrence avant validation.',queued_at_unix=1798606500,finished_at_unix=1798606520)]
DECISIONS = [dict(bot='revue',questions=[dict(id='question-1',item_title='Vérifier le contrat API',thread='main',text='Le changement de contrat est-il volontaire ?',context='Le champ de réponse public devient facultatif.',status='waiting_for_user')],automation_proposals=[],memory_proposals=[],native_chat=None),dict(bot='homelab',questions=[],automation_proposals=[dict(id='automation-1',name='Rapport quotidien',source_thread='main',status='pending_confirmation')],memory_proposals=[],native_chat=None)]
ITEMS = [dict(id=17,title='Vérifier le contrat API',state='todo',waiting=dict(kind='question',reason='Validation du propriétaire requise')),dict(id=18,title='Examiner les tests de concurrence',state='todo',brief='Comparer le comportement avec le contrat actuel.'),dict(id=16,title='Relire le correctif de logs',state='done')]

class Mock(BaseHTTPRequestHandler):
    def log_message(self,*_args): pass
    def reply(self, body, code=200, content_type='application/json'):
        data=json.dumps(body).encode() if content_type=='application/json' else body
        self.send_response(code)
        self.send_header('Content-Type',content_type)
        self.send_header('Content-Length',str(len(data)))
        self.send_header('Content-Security-Policy',"default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'")
        self.end_headers(); self.wfile.write(data)
    def authorized(self):
        if self.headers.get('Authorization')!='Bearer '+SECRET:
            self.reply({'error':'Jeton invalide'},401); return False
        return True
    def do_GET(self):
        path=urlparse(self.path).path
        if path in ('/','/style.css','/app.js'):
            filename={'/':'index.html','/style.css':'style.css','/app.js':'app.js'}[path]
            return self.reply((ROOT/filename).read_bytes(),content_type={'/':'text/html; charset=utf-8','/style.css':'text/css','/app.js':'application/javascript'}[path])
        if not self.authorized(): return
        if path=='/api/roster': return self.reply(dict(bots=BOTS,groups=GROUPS,folders=['Développement','Infrastructure']))
        if path=='/api/decisions': return self.reply(dict(decisions=DECISIONS))
        if path.startswith('/api/bot/'):
            return self.reply(dict(threads=[dict(name='main',archived=False,session_id='01234567-89ab-cdef-0123-456789abcdef')],queue=QUEUE,history=[dict(started_at_unix=1798606220,thread='main',trigger='chat',status='succeeded')],items=ITEMS))
        if path.startswith('/api/group/'):
            return self.reply(dict(id='ops',members=GROUPS[0]['members'],turns=GROUP_TURNS))
        if path=='/api/search': return self.reply(dict(hits=[dict(kind='task',bot='revue',item=17,title='Vérifier le contrat API',state='todo')]))
        self.reply({'error':'Route inconnue'},404)
    def do_POST(self):
        if not self.authorized(): return
        path=urlparse(self.path).path
        data=json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if path.endswith('/send'):
            assert data['request_id']
            if path.startswith('/api/bot/'):
                QUEUE.append(dict(id=data['request_id'],thread=data['thread'],prompt=data['prompt'],status='pending'))
            return self.reply(dict(status='accepted'))
        if path=='/api/group/ops/retry':
            assert data['request_id']=='turn-waiting',data
            GROUP_TURNS[1]['recipients'][0].update(status='succeeded',details='Distribution réconciliée',error=None)
            return self.reply(dict(status='succeeded'))
        if path=='/api/decisions/preview':
            return self.reply(dict(revision='exact-revision',item_title='Vérifier le contrat API',question=DECISIONS[0]['questions'][0]))
        if path=='/api/decisions/resolve':
            assert data['expect']=='exact-revision' and data['answer']=='Oui, vérifier les consommateurs.'
            DECISIONS[0]['questions'].clear()
            return self.reply(dict(status='resolved'))
        if path=='/api/roster/presentation':
            row=next(b for b in BOTS+GROUPS if b['id']==data['id']); row.update({k:v for k,v in data.items() if k in ('folder','favorite')}); return self.reply(dict(status='ok'))
        self.reply({'error':'Route inconnue'},404)

def main():
    p=argparse.ArgumentParser();p.add_argument('--screenshots',type=Path);args=p.parse_args()
    server=ThreadingHTTPServer(('127.0.0.1',0),Mock);Thread(target=server.serve_forever,daemon=True).start()
    url=f'http://127.0.0.1:{server.server_port}'
    try:
        with sync_playwright() as pw:
            browser=pw.chromium.launch(executable_path=os.environ.get('BOTINUUM_TEST_CHROMIUM'), args=['--no-sandbox'])
            page=browser.new_page(viewport={'width':1440,'height':1000}, device_scale_factor=1)
            errors=[];page.on('pageerror',lambda error: errors.append(str(error)))
            page.goto(url);page.get_by_label("Jeton d'accès").fill('incorrect');page.get_by_role('button',name='Ouvrir la console').click();page.get_by_text('Jeton invalide ou session expirée.').wait_for()
            page.get_by_label("Jeton d'accès").fill(SECRET);page.get_by_role('button',name='Ouvrir la console').click();page.get_by_role('heading',name='Vue d’ensemble',exact=True).wait_for()
            if args.screenshots:
                args.screenshots.mkdir(parents=True,exist_ok=True);page.screenshot(path=args.screenshots/'botinuum-dashboard.png')
            page.locator('#roster-nav').get_by_role('button',name='Revue de code').first.click(); page.get_by_role('heading',name='Conversation',exact=True).wait_for()
            if args.screenshots: page.screenshot(path=args.screenshots/'botinuum-desktop.png')
            page.get_by_label('Votre message').fill('<img src=x onerror=alert(1)>');page.get_by_role('button',name='Envoyer').click();page.get_by_text('Message accepté dans la file.').wait_for();page.get_by_text('<img src=x onerror=alert(1)>',exact=True).wait_for();assert not page.locator('.message img').count()
            page.get_by_role('button',name='Décisions').first.click();page.get_by_role('button',name='Examiner').first.click();page.get_by_label('Votre réponse').fill('Oui, vérifier les consommateurs.');page.get_by_role('button',name='Répondre et reprendre').click();page.get_by_text('Décision confirmée.').wait_for()
            page.get_by_role('searchbox').fill('contrat');page.get_by_role('button',name='Lancer la recherche').click();page.get_by_text('#17 · Vérifier le contrat API').wait_for()
            page.locator('#roster-nav').get_by_role('button',name='Équipe technique').click();page.get_by_role('heading',name='Conversation du groupe').wait_for();assert page.get_by_role('button',name='Reprendre la distribution').count()==3;page.get_by_role('button',name='Reprendre la distribution').first.click();page.get_by_text('Distribution réconciliée',exact=True).wait_for();assert page.get_by_role('button',name='Reprendre la distribution').count()==2;page.get_by_label('revue',exact=True).uncheck();page.get_by_label('Message au groupe').fill('État des services ?');page.get_by_role('button',name='Envoyer').click();page.get_by_text('Message accepté dans la file.').wait_for()
            page.get_by_role('button',name='Déconnexion').click();page.get_by_label("Jeton d'accès").wait_for();assert not page.evaluate('sessionStorage.length || localStorage.length')
            narrow=browser.new_page(viewport={'width':390,'height':844},device_scale_factor=1,is_mobile=True,has_touch=True)
            narrow.goto(url);narrow.get_by_label("Jeton d'accès").fill(SECRET);narrow.get_by_role('button',name='Ouvrir la console').click();narrow.get_by_role('heading',name='Vue d’ensemble',exact=True).wait_for()
            narrow.get_by_role('button',name='Ouvrir le menu').click();narrow.locator('#roster-nav').get_by_role('button',name='Revue de code').first.click();narrow.get_by_role('heading',name='Conversation',exact=True).wait_for()
            assert narrow.evaluate('document.documentElement.scrollWidth <= window.innerWidth');narrow.wait_for_function("getComputedStyle(document.getElementById('sidebar')).visibility === 'hidden'")
            if args.screenshots: narrow.screenshot(path=args.screenshots/'botinuum-mobile.png')
            assert not errors,errors
            browser.close()
    finally: server.shutdown();server.server_close()
    print('Frontend smoke: login/logout, conversation, literal rendering, decision, search, group and 390px mobile OK (fictitious API).')

if __name__=='__main__': main()
