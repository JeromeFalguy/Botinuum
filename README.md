# Botinuum

*Tes bots gardent le fil.*

Une CLI Rust locale pour lancer des bots persistants avec Claude Code ou Codex et gérer leur todo. L’agent choisit quoi ajouter ; Botinuum stocke et affiche la liste. Pas de connexion GitLab, pas de framework d’agents ni de compte Botinuum.

## Prise en main

Depuis Ubuntu WSL, installe Rust 1.85 ou plus récent via [rustup](https://rustup.rs/) et un compilateur C (`sudo apt install build-essential` si nécessaire). SQLite est compilé avec le binaire ; aucun paquet SQLite séparé n’est requis à l’exécution.

Depuis la racine du dépôt :

```bash
cargo install --path . --locked
botinuum --version
```

Le dépôt est un workspace Cargo : le package `botinuum` reste à la racine.
Pour recevoir des webhooks, installe séparément le package optionnel
`cargo install --path crates/relay --locked` (binaire `botinuum-relay`).
Le [guide du relais GitHub/GitLab](relay/README.md) couvre son déploiement.

Si le binaire n’est pas encore accessible, vérifie que `$HOME/.cargo/bin` est dans le PATH. Pour l’essayer sans l’installer : `cargo run -- --help`.

### Console locale et organisation

Le [guide de la console](docs/console.md) montre comment inscrire tes bots existants, gérer groupes/dossiers/favoris, rechercher les tâches et ouvrir le tableau de bord web local. Tu peux accéder à un serveur distant via un tunnel SSH privé sans exposer de port HTTP.

### Utiliser une todo

```bash
botinuum --bot revue add --key t42 --title "Vérifier le contrat"
botinuum --bot revue list
botinuum --bot revue show 1  # utiliser l’identifiant affiché
botinuum --bot revue note 1 --file note.md
botinuum --bot revue done 1
botinuum --bot revue list --state done
botinuum --bot revue reopen 1
```

- Chaque agent peut définir `BOTINUUM_BOT` dans son environnement, puis appeler la CLI sans répéter `--bot`. L’option `--bot` l’emporte ; sinon la liste par défaut est `default`.
- Une même clé dans une même liste ne crée pas de doublon et ne réouvre pas un item terminé. Un item peut inclure un lien HTTP(S), une priorité numérique et une note locale. Les liens ne sont jamais ouverts par la CLI.
- `--json` est disponible sur toutes les commandes pour les scripts. Sur `add`, la sortie contient `id` et `created`. Sur `list` : un tableau, par défaut des items ouverts.
- Le stockage est local : `${XDG_STATE_HOME:-$HOME/.local/state}/bot-items/items.sqlite`. Pour une autre base, `--db chemin.sqlite` avant la commande. Les commandes ne sont pas un contrôle d’accès contre un autre processus du même utilisateur.

## Donner la CLI à un agent

`botinuum --bot mon-bot context` produit le bloc à injecter dans les instructions de démarrage d’un agent. Le [guide agent](GUIDE-AGENT.md) explique l’intégration et donne les commandes JSON. Le lanceur intégré l’injecte pour Claude Code et Codex.

## Lancer un bot Claude Code

Claude Code **2.1.257+**, installé dans WSL et déjà authentifié, est nécessaire pour ce parcours. Les commandes de todo seules n’en dépendent pas. Le lanceur est local : un bot, une session Claude persistante, des réveils manuels ou déclenchés.

```bash
mkdir -p "$HOME/bots-botinuum"
botinuum bot init --id revue --dir "$HOME/bots-botinuum/revue"
botinuum bot run --dir "$HOME/bots-botinuum/revue" --prompt "Bonjour ! Quelle est ta mission ?"
```

Utilise un identifiant unique par bot : il sert aussi à sélectionner sa
todo. Le dossier doit être neuf à l’initialisation. Modifie ensuite
**SOUL.md** pour donner sa mission au bot.

### Tester Claude et la todo avant de copier un bot Orca

Dans WSL, vérifie `claude --version` et `claude auth status`. Pour ce
premier essai, utilise une mission fictive et une base SQLite dédiée.
Le profil partagé conserve les règles et intégrations de ton Claude Code
habituel ; vérifie-les avant de le lancer. Si tu veux une connexion distincte,
choisis le [profil dédié](#choisir-un-profil--local-ou-serveur).

```bash
ROOT="$(mktemp -d "$HOME/botinuum-essai.XXXXXX")"
BOT="$ROOT/bot"
DB="$BOT/items.sqlite"
ID="$(basename "$ROOT" | tr . -)"
botinuum bot init --id "$ID" --agent claude --profile shared --dir "$BOT"

printf '%s\n' 'Commence tes réponses par PAPRIKA.' > "$BOT/SOUL.md"
botinuum --db "$DB" bot run --dir "$BOT" --prompt \
  "Retiens le mot LUCIOLE dans cette conversation. Avec l’outil MCP Botinuum, crée un item de titre 'Vérifier le réveil' et de clé essai-claude. N’utilise ni Bash ni d’autre outil."
botinuum --db "$DB" --bot "$ID" list --state todo --json

printf '%s\n' 'Commence tes réponses par CUMIN.' > "$BOT/SOUL.md"
botinuum --db "$DB" bot run --dir "$BOT" --prompt \
  "Rappelle le mot du premier réveil. Utilise uniquement les outils MCP Botinuum pour retrouver l’item de clé essai-claude et le marquer terminé."
botinuum --db "$DB" --bot "$ID" list --state done --json
botinuum bot history --dir "$BOT" --limit 2 --json
```

Attendu : un item ouvert après le premier tour, le **même ID d’item** en
`done` après le deuxième, une deuxième réponse qui combine **CUMIN** et
**LUCIOLE**, et deux lignes du journal `start` / `resume` avec le même
`session_id`. Aucun relais, dépôt métier ni cron n’est nécessaire.

Botinuum expose à Claude six outils MCP locaux pour la todo (ajouter,
lister, lire, noter, terminer, rouvrir). Le lanceur préautorise ces outils
ainsi que `Edit` et `Write` limités à `MEMORY.md` à la racine du dossier
de travail. Bash reste soumis aux règles du profil Claude. Les outils MCP
visent la base et la liste du réveil et n’acceptent aucun
chemin à lire. Le serveur transite par stdin/stdout, sans port réseau.
Les refus imposés par la configuration de Claude Code restent applicables.
Si les outils n’apparaissent pas, vérifie que le profil ou la politique
d’entreprise autorise le serveur local `botinuum_todo` ; ne désactive pas
les contrôles de permission pour contourner ce refus.

Pour tester la mémoire entre deux réveils, ajoute un fait fictif et vérifie
qu’il apparaît dans le fichier, puis demande au bot de le relire :

```bash
MEMORY="$BOT/MEMORY.md"
# Avec protectControl, utilise MEMORY="$BOT/work/MEMORY.md" et DB="$BOT/work/items.sqlite".
botinuum --db "$DB" bot run --dir "$BOT" --prompt \
  "Utilise Edit pour noter dans MEMORY.md que je préfère les tableaux courts."
grep -F 'tableaux courts' "$MEMORY"
botinuum --db "$DB" bot run --dir "$BOT" --prompt \
  "Quelle préférence de présentation est inscrite dans MEMORY.md ?"
```

Le bot travaille dans son propre dossier. `AGENTS.md` porte le socle commun ; `CLAUDE.md` l’importe avec `@AGENTS.md`. À chaque réveil, Botinuum compose un fichier temporaire privé avec **SOUL.md**, la capacité todo et **MEMORY.md** (présentée comme des faits), puis le transmet à Claude via `--append-system-prompt-file`. Le drapeau `--system-prompt-snapshot off` lui demande de reconstruire le prompt à la reprise au lieu de réutiliser sa version initiale. Voir [les options Claude Code](https://code.claude.com/docs/en/cli-reference#system-prompt-flags).

`state.json` garde l’identifiant déjà réservé. Si une reprise échoue, elle
ne démarre pas une autre conversation en silence. Si le premier réveil a
échoué avant de créer la session Claude, corrige d’abord la cause (version,
connexion ou politique). Vérifie ensuite l’identifiant affiché et, seulement
si tu veux repartir avec une nouvelle conversation, archive-le :

```bash
botinuum bot status --dir "$BOT"
botinuum bot reset-session --dir "$BOT" --expect ID_AFFICHE
```

La commande vérifie l’ID et refuse si un réveil est en cours. Elle archive
l’état actif sans effacer le transcript du moteur, la todo ni `runs/`.
Le réveil suivant crée une nouvelle session. Les journaux gardent dates,
ID et statut, pas les messages ; les conversations restent chez Claude Code.
Les droits et approbations sont ceux de Claude Code : les consignes du bot
ne sont pas un contrôle d’accès.

Un réveil concurrent dans le même dossier est refusé. Pour envoyer un message en attente, utilise `bot chat send` (voir ci-dessous). Exécuter le bot avec un modèle utilise ton accès Claude habituel.

## Lancer un bot Codex

Installe [la CLI Codex](https://learn.chatgpt.com/docs/cli), connecte-la avec `codex login`
via ton compte ChatGPT et vérifie avec `codex login status`. Pour un test sur
l’abonnement, utilise une installation configurée pour le fournisseur OpenAI
par défaut et sans clé API active. Botinuum réutilise la connexion de la CLI ;
il ne lit, ne déplace ni ne demande de jeton.

Depuis WSL, choisis un dossier inexistant dans ton système de fichiers Linux :

```bash
mkdir -p "$HOME/bots-botinuum"
BOT="$HOME/bots-botinuum/revue-codex"
botinuum bot init --id revue-codex --agent codex --dir "$BOT"
botinuum --db "$BOT/items.sqlite" bot run --dir "$BOT" --prompt "Retiens le mot LUCIOLE dans cette conversation. Utilise la CLI Botinuum pour créer un item de test avec la clé test-codex. N’accède à aucun dépôt."
botinuum --db "$BOT/items.sqlite" bot run --dir "$BOT" --prompt "Quel mot t’ai-je demandé de retenir ? Réponds sans utiliser d’outil."
botinuum --db "$BOT/items.sqlite" --bot revue-codex list --json
```

Tu dois retrouver LUCIOLE, l’item de test et le même identifiant dans les deux
journaux de `runs/`. Pour tester l’actualisation de la mission, modifie
`SOUL.md` entre les deux réveils en demandant à Codex de commencer sa réponse
par CUMIN. Conserve le même utilisateur et le même `CODEX_HOME` pour retrouver
l’historique géré par Codex.

Botinuum utilise [Codex App Server](https://learn.chatgpt.com/docs/app-server)
en JSON-RPC local (stdio, aucun port réseau). À la création et à la reprise des réveils, une consigne
`developerInstructions` indique comment traiter le contexte du réveil. Botinuum
transmet la mission, la mémoire et la description de la todo dans un bloc
actualisé à chaque tour, distinct de la demande. Ce bloc n’est pas le prompt
système : changer `SOUL.md` ne réécrit pas les anciennes instructions ou
l’historique. Le thread est repris par son ID ; si la reprise échoue, une
nouvelle session n’est pas créée.
`AGENTS.md` est chargé directement par Codex. Les réveils Codex ne demandent pas
d’approbation interactive : le sandbox `workspace-write` autorise les écritures
dans le dossier du bot sans escalade. Pour les réveils Codex, la base par défaut est `items.sqlite` dans le dossier du bot. Pour la consulter avec la CLI todo, précise `--db "$BOT/items.sqlite"`. Un éventuel `--db` personnalisé doit aussi être accessible au bot dans son sandbox ; réutilise le même chemin à chaque réveil.
Pour changer de moteur, crée un autre bot : une session existante n’est pas
convertible d’un moteur à l’autre.

### Accès réseau des commandes Codex

Par défaut, le sandbox `workspace-write` coupe les connexions sortantes
des commandes du bot. Pour un bot qui doit joindre une forge ou cloner un
dépôt, ajoute à la configuration [Codex](https://developers.openai.com/codex/config-reference)
de son profil :

```toml
[sandbox_workspace_write]
network_access = true
```

Le fichier est `profile/.codex/config.toml` dans le dossier d’un bot dédié,
ou `$CODEX_HOME/config.toml` pour un profil partagé (`~/.codex/config.toml`
par défaut).

Pour régler l’accès bot par bot, ajoute `"codexNetworkAccess": true` ou
`false` à son `bot.json`. Ce champ prime sur la valeur du profil à la
création et à la reprise de la session. En son absence, la configuration
du profil s’applique. Le sandbox reste en `workspace-write` avec les
approbations désactivées pour les réveils automatiques. Dans le terminal natif, Codex peut demander une approbation à l’utilisateur. Ce réglage concerne les commandes du bot. La
connexion de Codex à son fournisseur de modèle est distincte.

## Changer de moteur sans perdre ses fils

Le changement s’effectue au niveau du bot, pas du processus en cours.
Ferme le chat natif et traite les messages en attente avant de changer.
La mission, la mémoire, les fichiers de travail, la todo et les journaux
restent en place. Claude et Codex ne partagent pas un format de transcript :
Botinuum ne prétend donc pas convertir leurs conversations. Chaque fil garde
son identifiant natif par moteur. En revenant au moteur d’origine, il reprend
le même identifiant (si la session existe toujours dans le profil).

1. Demande à chaque fil existant de résumer son travail en cours : objectifs,
   décisions, éléments traités, fichiers, actions restant à faire, questions.
   Relis les résumés ; retire les secrets et les détails inutiles.
   L’aperçu indique les fils (y compris archivés) dont la session nécessite
   un résumé. Aucun modèle n’est appelé par la commande de changement.
2. Enregistre ces résumés validés dans un fichier JSON, par exemple :

   ```json
   {
     "main": "Objectif et décisions courantes. Prochaine action…",
     "audit": "Audit en cours, fichiers concernés et reste à faire…"
   }
   ```
3. Prévisualise puis applique explicitement le changement :

   ```bash
   botinuum bot switch-engine --dir "$BOT" --to codex
   botinuum bot switch-engine --dir "$BOT" --to codex --handoff-file handoff.json
   # Recopie le champ revision de l'aperçu que tu as lu et validé.
   botinuum bot switch-engine --dir "$BOT" --to codex --handoff-file handoff.json --apply --expect claude --expect-revision REVISION
   botinuum bot chat list --dir "$BOT" --json
   ```

Le premier appel, sans fichier, affiche les résumés manquants.
L’aperçu détaillé affiche les identifiants source et cible, le résumé
exact par fil, la base de todo retenue, les options source et une révision.
Cette révision est exigée lors de la confirmation : un nouveau tour, une
modification de la file, des fils, des réglages ou du fichier de reprise
invalide l'ancien aperçu. Refais l'aperçu après toute modification. Un bot
sans session peut changer sans fichier de reprise. Si une base personnalisée
était utilisée, passe son chemin avec `--db` avant `bot switch-engine` :
la commande ancre la base retenue pour les moteurs suivants. Vérifie le chemin
dans l’aperçu. Après changement, une base différente est refusée.

Le profil et `protectControl` ne changent pas. En profil dédié, le dossier
de configuration du moteur cible est créé sans importer les identifiants
de connexion du moteur précédent : utilise `bot login` si nécessaire.
Le modèle et l’effort source sont archivés et retirés de la configuration
active pour éviter d’envoyer un réglage incompatible au moteur cible.
Configure les options du moteur cible après le changement ; une option
réseau Codex précédemment choisie est restaurée et affichée à l’aperçu
lors d’un retour à Codex. Si un fil Codex existe déjà, son mode de prompt
d’origine est conservé.

Le moteur initial conserve son `state.json` (et ceux des fils nommés).
L’autre utilise `state-codex.json` ou `state-claude.json` suivant le cas.
Utilise `bot status --json` et `bot chat list --json`, plutôt que de lire
directement `state.json`, pour obtenir la session active. Le champ
`engine_sessions` liste les références natives par moteur. Les anciens
transcripts restent dans leurs profils respectifs ; `bot history` conserve
les anciens journaux et renseigne désormais le moteur des nouveaux tours.
Le dossier `switches/` contient les manifestes de changement, avec les
résumés et références de session à cet instant. Évite de le versionner ou de
le modifier, ainsi que le champ géré `engineSwitch` de `bot.json` : c’est
ce dernier, écrit atomiquement, qui sélectionne la session active.
Le résumé correspondant au fil est injecté comme donnée de reprise dans
le contexte de chaque lancement, sans mêler les autres fils. Les messages
postérieurs du fil priment sur ce résumé.

Le changement n’exécute pas de tâche, ne crée aucune session native et ne
déclenche pas de connexion au modèle. Une file avec un message en attente
ou une exécution incertaine doit être traitée dans le moteur source avant
de changer (`bot chat queue`, `bot chat drain`, ou relance explicite après
vérification des effets éventuels). Un arrêt avant le commit de la
configuration laisse l’ancien moteur actif ; les fichiers de préparation
éventuels restent inactifs, et aucun transcript n’est supprimé.

## Conversations natives et fils par tâche

`bot chat open` ouvre **le vrai terminal Claude Code ou Codex**, avec le
même dossier de travail, profil, mission, mémoire et protection que les
réveils. Aucune nouvelle interface ni runtime d'agent. Le moteur gère les
pièces jointes, le transcript et les demandes de permission.

```bash
botinuum bot chat open --dir "$BOT"                       # fil principal
botinuum bot chat new --dir "$BOT" --name audit
botinuum bot chat open --dir "$BOT" --thread audit        # fil de travail distinct
botinuum bot chat list --dir "$BOT" --json
botinuum bot history --dir "$BOT" --thread audit --json
botinuum bot run --dir "$BOT" --thread audit --prompt "Relis le résultat"
botinuum bot chat archive --dir "$BOT" --thread audit
botinuum bot chat reopen --dir "$BOT" --thread audit
botinuum bot chat open --dir "$BOT" --thread audit        # même conversation
```

- Les bots existants conservent leur `state.json` pour le fil `main`.
  Les autres fils ont un identifiant indépendant dans
  `chats/<nom>/state.json` ; chacun partage SOUL, MEMORY, todo et profil.
  Les déclencheurs continuent de viser `main` par défaut. Ils peuvent aussi
  cibler un fil existant ou ouvrir un nouveau fil par exécution.
- Aucun historique n'est supprimé par l'archivage. Un fil archivé doit être
  rouvert avant de recevoir de nouveaux messages ; `bot reset-session
  --thread audit --expect ID` permet, distinctement, de repartir d'une
  nouvelle session si une session est irrécupérable.
- La première ouverture Codex prépare un thread persistant via App Server,
  vérifie son ID depuis un second processus, puis ouvre `codex resume ID`,
  sans tour artificiel ni modèle appelé au démarrage. Claude réserve un ID ;
  quitter un chat neuf sans envoyer de message ne laisse pas de session vide.
  Les versions de référence sont Claude Code 2.1.353 et Codex CLI 0.149.0.
  Pour un bot protégé, Codex doit être 0.149.0 ou exposer l'option
  `--no-daemon`, afin de ne pas réutiliser un processus moteur non protégé.
- Avec Codex natif, la mission et la mémoire actuelles sont aussi chargées
  comme instructions de projet via un `AGENTS.override.md` géré et privé
  (0600) à la racine du bot, hors `work/` si protégé. Codex ne réinjecte
  pas les instructions développeur changées dans une conversation existante ;
  ce fichier permet de recharger le contexte sans exposer son texte dans
  les arguments du processus. Botinuum le régénère à chaque lancement
  après la première ouverture native et conserve `AGENTS.md` d'origine.
  Ne modifie pas ce fichier généré, ne le versionne pas. Un override
  préexistant non géré est laissé intact ; le lancement natif le signale
  et refuse de le remplacer. La racine de projet Codex est le dossier
  contenant `bot.json` (pas un dépôt Git imbriqué).
- Botinuum ne pilote pas les raccourcis natifs. Dans Claude (2.1.275+),
  `Entrée` met le message en attente, `Ctrl+Entrée` le transmet
  immédiatement quand le moteur le permet (ou interrompt et envoie après),
  `Échap` interrompt le tour. Dans Codex 0.149, `Tab` met en file et
  `Entrée` demande une relance au tour actif ; `Échap` interrompt.
  Voir les [contrôles Claude](https://code.claude.com/docs/en/interactive-mode)
  et les indications de la version de Codex installée. Les politiques
  natives et les restrictions Landlock restent actives. Les réveils
  non interactifs ne demandent ni ne devinent les approbations humaines.
- Utilise `bot chat new/open` pour changer de fil et non les commandes
  moteur `/clear`, `/new` ou `/resume` vers un autre UUID : Botinuum garde
  l'identifiant de la conversation ouverte. Ne détache pas une conversation
  du processus natif en cours. Les contrôles natifs de relance et d'arrêt
  restent locaux au terminal ; une session headless ne possède pas de
  terminal interactif.

### Messages en attente (sans nouveau daemon)

```bash
botinuum bot chat send --dir "$BOT" --prompt "Vérifie les tests" --json
botinuum bot chat send --dir "$BOT" --thread audit --prompt "Résumé" --json
botinuum bot chat queue --dir "$BOT" --json
botinuum bot chat drain --dir "$BOT"
botinuum bot chat retry --dir "$BOT" --id ID_DU_MESSAGE_ECHOUE
```

`chat send` est le parcours d'envoi : si le bot est libre, il traite la
file FIFO ; s'il est occupé, le message reçoit un ID et le CLI renvoie
`queued`. Après un réveil headless, la file est traitée avant de libérer
le verrou (le processus du réveil peut donc rester en cours après son résultat). Pendant une ouverture native, le verrou est gardé **jusqu'à
la fermeture du terminal** : utilise alors les commandes du terminal pour
parler immédiatement au fil courant. Les messages externes sont traités
à sa fermeture. Les bots partagent leur mémoire et un seul tour moteur
peut s'exécuter à la fois par bot, même si les messages visent des fils
différents. Les messages en file utilisent le profil et l'environnement du
processus qui les traite ; avec un profil partagé, ouvre et réveille le bot
sous le même compte et avec le même dossier de configuration moteur. Sur
Unix (Linux/WSL compris), le processus moteur conserve
également le verrou si le lanceur Botinuum est tué seul : il faut fermer
le moteur encore vivant avant de relancer. En cas de descendant du moteur
toujours actif, ne supprime pas le fichier `.run.lock` : attends sa fin
ou arrête ce processus en connaissance de cause, puis lance `chat drain`.
La protection de la durée de vie du verrou après arrêt brutal est testée
sur Linux, pas sur Windows natif. Le verrou est un mécanisme coopératif de
synchronisation, pas une frontière de sécurité contre un moteur hostile.

Le journal SQLite privé `chat-queue/items.sqlite` conserve les messages,
leur réponse ou erreur (tronquée à 64 Kio) et leur statut. Attention :
contrairement à `runs/`, il contient du texte de conversation ; ne le
partage pas ni ne le versionne. Il est hors de `work/` pour les bots
protégés. En cas d'arrêt brutal, `chat drain` reprend les messages
pendants ; un message déjà réservé dont le résultat est inconnu n'est
**jamais rejoué automatiquement**. `chat retry` en fait une nouvelle
tentative explicitement, en conservant la trace de l'ancienne.
Les opérations pourraient déjà avoir eu des effets : vérifie avant de
relancer. Aucune garantie d'exécution exactement une fois.

`bot run` et `bot wake` gardent leur fonctionnement initial (erreur si
le verrou est occupé). Les événements de forge ne sont pas ajoutés à la
file des messages manuels. Les résumés JSON de réveil restent uniques.

## Choisir un profil : local ou serveur

Le profil fait partie de `bot.json` : `"profile": "shared"` ou
`"profile": "dedicated"`. Ce choix ne dépend pas du lieu d’exécution.
Un bot créé avant la 0.6 reste partagé et reprend la même session ; il n’y
a ni déplacement de données ni nouvelle connexion. Ne change pas le profil
ni `protectControl` après le premier démarrage : crée un autre bot et
copie sa mission et sa mémoire pour changer de mode.

**Local, comme Orca.** Utilise explicitement ton accès habituel et tes
MCP, plugins et réglages existants. N’utilise ce profil qu’avec les droits que
tu veux réellement donner au bot :

```bash
BOTS="$HOME/bots-botinuum"
mkdir -p "$BOTS"
botinuum bot init --id revue-locale --agent claude --profile shared --dir "$BOTS/revue-locale"
```

**Serveur autonome.** Sur un compte Linux dédié non privilégié, installe
le moteur, puis crée et connecte le bot sous ce compte :

```bash
BOTS="$HOME/bots-botinuum"
mkdir -p "$BOTS"
BOT="$BOTS/revue-serveur"
botinuum bot init --id revue-serveur --agent claude --profile dedicated --dir "$BOT"
botinuum bot login --dir "$BOT"
botinuum bot run --dir "$BOT" --prompt "Résume ta mission sans utiliser d’outil."
```

Le profil dédié garde sa connexion et ses sessions sous `profile/`.
Il utilise un HOME et un dossier moteur distincts, sans importer les variables
d’identification de ton shell. Garde le binaire du moteur dans le PATH du
compte de service, y compris dans cron. Le bloc `mcpServers` de `bot.json`
permet de sélectionner des serveurs locaux pour les deux moteurs (voir ci-dessous).
Pour les anciens bots Claude dédiés, `mcp.json` reste compatible : ses serveurs
sont conservés ; un doublon avec `bot.json` est refusé. Les politiques
d’entreprise du moteur continuent de s’appliquer. Botinuum ne lit ni ne
copie les jetons de connexion.

**Protection des écritures.** Le profil dédié active `"protectControl": true`
à la création ; le profil partagé peut l’activer aussi avec
`bot init --protect-control`. Il faut un noyau Linux/WSL2 avec Landlock
activé. À partir de l’ABI 3 (noyau amont 6.2+), Landlock protège aussi les
troncatures. Avec l’ABI 1 ou 2, Botinuum complète Landlock par un filtre
seccomp sur x86_64 et aarch64 little-endian. Le mode sélectionné s’affiche
sur stderr. Si le noyau refuse d’appliquer la protection, le moteur ne
démarre pas. Pour un essai local en connaissance de cause,
`--no-protect-control` à la création désactive cette protection.

Le mode de compatibilité prend en charge les noyaux WSL 5.15 qui
exposent Landlock ABI 1. Il a deux conséquences sur les écritures.

- Avec l’ABI 1, un renommage ou un lien entre deux dossiers renvoie
  `EXDEV`, y compris entre deux sous-dossiers de `work/`. Les
  renommages dans un même dossier fonctionnent. Avec l’ABI 2,
  les déplacements permis par Landlock fonctionnent.
- Avec l’ABI 1 ou 2, `truncate(chemin)` et les ouvertures en lecture seule
  avec troncature sont refusés, même dans `work/`. Les écritures avec
  troncature, `ftruncate` sur un descripteur inscriptible, SQLite et
  les redirections shell continuent de fonctionner.

Vérifie la version du noyau avec `uname -r`. Sous WSL, pour obtenir
un noyau plus récent, lance `wsl --update` depuis PowerShell. Après
avoir terminé le travail dans les distributions, lance `wsl --shutdown`,
rouvre Ubuntu et vérifie à nouveau `uname -r`.

- En mode protégé, l’agent travaille dans `work/` (mémoire, fichiers de
  travail, todo `work/items.sqlite` et dossier temporaire). Le pré-check
  `fileExists` y cherche son fichier. Pour lire la todo, utilise
  `botinuum --db "$BOT/work/items.sqlite" --bot revue-serveur list`.
- Les fichiers `bot.json`, `SOUL.md`, `state.json` et `runs/` restent
  à la racine, en dehors des dossiers où le moteur peut ouvrir des fichiers en
  écriture ou en créer, supprimer ou renommer. Le lanceur, lui, peut toujours
  les écrire. Codex peut aussi écrire dans son profil. En réveil, Claude
  peut écrire dans les dossiers d’activité de son profil (`projects/`,
  `debug/`, `session-env/`, `sessions/`, `todos/` et `tasks/`).
  Les réglages utilisateur et les fichiers de connexion de Claude restent
  en lecture seule. La connexion interactive via `bot login` peut mettre à
  jour le profil dédié. Si Claude demande une nouvelle authentification,
  reconnecte le profil avant le prochain réveil.
- Lors d’un réveil Claude protégé, le lanceur charge les réglages utilisateur
  avec `--setting-sources user`. Pour des permissions ou des réglages propres
  au bot, place-les dans `claude-settings.json` à côté de `bot.json`.
  Le lanceur charge ce fichier s’il existe. Déplace dans ce fichier les
  réglages de projet ou locaux dont le bot a besoin.
- Ce périmètre d’écriture ne cache pas les fichiers lisibles, ne bloque pas
  le réseau et ne constitue pas un cloisonnement entre utilisateurs.
  Ne donne pas au compte de service accès à tes fichiers ni à un autre
  processus privilégié. Donne au bot des droits GitLab minimaux et ne stocke
  ni secrets ni jetons dans sa mission ou sa mémoire.

**Valider le noyau avant de déployer :**

```bash
BOTINUUM_REQUIRE_LANDLOCK=1 cargo test --locked --test profiles \
  shared_and_dedicated_profiles_protect_control_or_fail_closed -- --nocapture
```

Le test lance un Claude simulé et affiche le mode actif. Il vérifie que
la mission, la configuration, l’état et les journaux sont protégés et que
les écritures dans `work/` fonctionnent. Teste ensuite la connexion et
deux réveils réels avec ton moteur avant d’activer un cron.

En profil dédié protégé, un tour Codex peut écrire dans `profile/.codex/`
et les dossiers XDG de son profil, mais pas dans la configuration ni les
transcripts Claude conservés dans le même bot après un changement de moteur.
La connexion interactive explicite reste le parcours prévu pour les identifiants.

## Création guidée et réglages du moteur

Sans lancer de modèle et sans créer le dossier du bot, prépare un brouillon
éditable à partir d'une description naturelle :

```bash
BOT="$HOME/bots-botinuum/revue"
botinuum bot create --dir "$BOT" --id revue --agent claude --profile shared \
  --mission "Préparer chaque matin les MRs les plus importantes à relire" > mission.md
# Relis et corrige mission.md dans ton éditeur. Rien n'est encore créé.
botinuum bot create --dir "$BOT" --id revue --agent claude --profile shared \
  --draft mission.md --apply
```

`--mission-file description.md` évite de placer le texte en argument de commande.
`--draft mission.md` sans `--apply` montre le Markdown exact sans écrire le bot.
`--apply` exige le fichier relu et n'écrase jamais un dossier existant. `bot init`
reste disponible pour la création directe avec le squelette historique.

Pour une **reformulation assistée facultative**, ajoute `--assist-claude` au
premier appel, avec Claude Code 2.1.353 et une clé API Anthropic explicitement
disponible dans `ANTHROPIC_API_KEY`; la requête peut consommer tes crédits API.
La proposition ne déclenche aucun bot. Le moteur du futur bot peut être Codex :
l'assistant de rédaction est Claude, dans un répertoire temporaire, en mode
bare avec outils désactivés, MCP vide, sans session persistée ni configuration
personnelle ou d'un autre bot. Ce mode utilise une clé API, pas ton abonnement
OAuth. Les éventuels réglages gérés par l'organisation au niveau système
restent sous le contrôle de Claude Code. L'aperçu hors ligne ne nécessite
aucun abonnement, clé, réseau ni moteur installé. Aucun appel n'est effectué
lors de la confirmation du brouillon.

Les réglages peuvent être saisis dans `bot.json` ou modifiés avec :

```bash
botinuum bot configure --dir "$BOT" --model sonnet --reasoning-effort high
botinuum bot configure --dir "$BOT"   # affiche les overrides actuels
botinuum bot configure --dir "$BOT" --clear-model --clear-reasoning-effort
```

Les clés JSON sont `model` et `reasoningEffort`, facultatives. Claude accepte
`low`, `medium`, `high`, `xhigh`, `max` ; Codex accepte `none`,
`minimal`, `low`, `medium`, `high`, `xhigh`. Le moteur et le modèle
choisis doivent effectivement supporter l'effort demandé. Le lanceur ne
vérifie pas les droits de ton compte ou la disponibilité des modèles.
Les overrides s'appliquent au démarrage ou à la reprise, en chat natif et
en réveil, sans remplacer la session ; un réglage absent laisse le moteur
choisir selon ses propres préférences et l'état de sa session.
Ne modifie pas les réglages pendant un tour ; `bot configure` prend le
verrou et conserve les autres clés du fichier.

## Mission et prompt système

Dans `bot.json`, `"systemPromptMode": "append"` est le mode par défaut,
y compris pour un dossier déjà créé sans ce champ. Tu peux choisir `"replace"`
pour un bot au rôle spécialisé :

| Moteur | `append` | `replace` |
| --- | --- | --- |
| Claude Code | Conserve le prompt Claude et ajoute la mission, la mémoire et la todo. | Remplace le prompt Claude par le socle Botinuum et ce même contexte. Effectif au prochain réveil. |
| Codex | Conserve les instructions de base Codex et reçoit le contexte Botinuum. | Remplace les instructions de base à la création du thread. La mission reste dans le bloc actualisé à chaque réveil. Choisir le mode **avant le premier réveil**. |

Changer de mode ne modifie pas les permissions du moteur. La mission n’est
pas un verrou : pour un bot de revue incapable de publier, donne-lui un
accès GitLab en lecture seule. La logique MR ne fait pas partie de Botinuum.

### Historique de la mémoire

Le lanceur conserve les versions **observées** de `MEMORY.md` (dans
`work/` quand `protectControl` est actif), avant et après chaque tour
headless ou ouverture du terminal natif, y compris les tours échoués. Deux
versions successives identiques ne sont pas dupliquées. Les anciens bots
commencent avec le premier contenu observé. Si le lanceur est interrompu, la
prochaine commande de mémoire ou le prochain tour récupère le dernier contenu
présent lorsque le verrou redevient libre. Ce n'est pas une sauvegarde de
chaque frappe ni de versions écrasées entre deux observations.

```bash
botinuum bot memory list --dir "$BOT"
botinuum bot memory show --dir "$BOT" --id "$VERSION"
botinuum bot memory diff --dir "$BOT" --from "$VERSION"
# Aperçu de la restauration et empreinte attendue :
botinuum bot memory restore --dir "$BOT" --id "$VERSION"
botinuum bot memory restore --dir "$BOT" --id "$VERSION" --apply --expect "$EMPREINTE"
```

Les commandes renvoient du JSON, avec le contenu exact et/ou un diff borné
(les lignes communes en tête et en fin sont omises). `diff --to UUID` permet
de comparer deux versions historiques. La restauration refuse un aperçu
périmé, garde la version courante dans l'historique et crée une nouvelle
version sans réécrire les anciennes. L'absence du fichier est distinguée
d'un fichier vide.

Les versions sont stockées dans `memory-history/` à la racine du bot (hors
`work/` pour les bots protégés), avec des permissions privées. Un bot
non protégé conserve le modèle de confiance coopératif ; l'historique
n'est pas une frontière de sécurité ni un chiffrement. Ne place jamais de
secrets dans MEMORY.md et traite aussi ses sauvegardes comme sensibles.
Le fichier doit être UTF-8, ordinaire, sans liens symboliques/physiques,
et limité à 64 Kio. Si un moteur produit une mémoire illisible ou trop
grande, le journal du tour conserve le résultat réel et signale l'échec
du checkpoint sur stderr. Corrige le fichier localement avant le prochain
lancement. Les versions précédentes restent consultables via
`list --saved-only` (sans lire le fichier endommagé) et `show`. Déplace
le fichier endommagé de côté avant de restaurer une version valide.

La limite est de 1 000 versions. Aucun ancien contenu n'est supprimé
automatiquement ; lorsqu'elle est atteinte, les nouveaux tours refusent
de démarrer avant une purge explicite et confirmée. Par exemple pour
conserver les 100 versions les plus récentes :

```bash
botinuum bot memory prune --dir "$BOT" --keep 100
botinuum bot memory prune --dir "$BOT" --keep 100 --apply --expect "$EMPREINTE"
```

### Entretien périodique de la mémoire

Sur un **profil dédié** (Claude ou Codex), opt-in : le planning existant lance
un tour éphémère au prochain créneau UTC, avec le modèle/effort configurés pour
ce bot. Il ne transmet que la mémoire actuelle à réorganiser, sans SOUL,
transcript, todo, skills ou MCP Botinuum. Il n'ouvre ni ne remplace le fil
principal. Les outils de commande et les hooks sont désactivés avec les options
natives ; Codex désactive aussi apps/plugins et les notifications de profil.
Claude conserve les paramètres utilisateur de son
profil dédié (connexion) ; Codex refuse les MCP natifs de son profil, mais les
MCP déclarés dans bot.json ne sont pas chargés. On ne réutilise pas un profil
partagé car les paramètres et extensions personnels/entreprise ne peuvent pas
être isolés de façon vérifiée tout en gardant la connexion native. Aucun jeton
supplémentaire ni clé API n'est requis si le profil dédié est déjà connecté.
Utilise un profil dédié de confiance ; le modèle configuré est sollicité et
peut consommer ton abonnement ou des crédits. Le mode protégé limite en plus
les écritures à un dossier temporaire et au profil natif : MEMORY.md et les
propositions sont hors de ce périmètre, pas une isolation des lectures. Le mode
non protégé conserve le modèle de confiance coopératif.

```bash
# Activer le dimanche à 06:00 UTC ; bot scheduler serve/tick doit fonctionner.
botinuum bot memory-maintenance enable --dir "$BOT" --cron '0 6 * * 0'
# Essayer maintenant (consomme un tour du moteur si aucun brouillon ne reste).
botinuum bot automation run --dir "$BOT" --trigger botinuum-memory-maintenance
# Pauser ou reprendre comme toutes les automatisations.
botinuum bot automation pause --dir "$BOT" --trigger botinuum-memory-maintenance
botinuum bot automation resume --dir "$BOT" --trigger botinuum-memory-maintenance
botinuum bot memory-maintenance list --dir "$BOT"
botinuum bot memory-maintenance preview --dir "$BOT" --id "$PROPOSITION"
botinuum bot memory-maintenance apply --dir "$BOT" --id "$PROPOSITION" --expect "$REVISION"
# Ou rejeter avec la même révision relue :
botinuum bot memory-maintenance reject --dir "$BOT" --id "$PROPOSITION" --expect "$REVISION"
```

Une seule proposition en attente à la fois : les échéances suivantes ne
sollicitent pas le modèle tant qu'elle n'est pas traitée. Le diff et les deux
textes exacts sont disponibles via `preview`, le principal MEMORY.md n'est
changé qu'après confirmation de la révision. Si son contenu a changé depuis
la génération, il faut rejeter et régénérer (comparaison des octets, pas de
fusion automatique). L'application capture l'historique avant/après ; une
reprise après interruption ne remplace pas à nouveau un contenu déjà identique.
Les propositions en attente sont aussi signalées dans `bot decisions`.
La routine journalise son réveil comme les autres déclencheurs, sans UUID de
conversation. Un échec du modèle ne remplace pas la mémoire. Aucun modèle réel
n'est appelé par les tests automatisés.

Les propositions sont des données privées dans `memory-proposals/`, hors
`work/` en mode protégé. Elles contiennent les versions avant et après même
après rejet ; ne pas les publier. Limite 1000. Purge explicite des propositions
traitées uniquement (les propositions en attente ne sont jamais supprimées) :

```bash
botinuum bot memory-maintenance prune --dir "$BOT" --keep 20
botinuum bot memory-maintenance prune --dir "$BOT" --keep 20 --apply --expect "$EMPREINTE"
```

Cette purge est distincte de `bot memory prune` ; les deux stockages sont à
considérer lors d'une demande de suppression de données mémorisées.

### Compétences propres au bot

Dépose les compétences à charger dans le dossier du bot, par exemple :

```text
mon-bot/
  SOUL.md
  skills/
    revue/
      SKILL.md
      guide.md
    synthese/
      SKILL.md
```

Le contenu des `SKILL.md` est ajouté au contexte de Claude et de Codex,
dans l'ordre alphabétique, lors de chaque lancement (chat natif ou réveil).
Une compétence est un dossier contenant un fichier ordinaire `SKILL.md`
non vide. Les autres fichiers de la compétence peuvent être consultés
par le moteur si nécessaire ; ils ne sont pas injectés automatiquement.
Les liens symboliques sont refusés et l'ensemble des compétences est limité
à 64 Kio. Sur un bot protégé, `skills/` se trouve à côté de `SOUL.md`,
hors du dossier `work/` inscriptible. Une modification est prise en compte
au prochain lancement, pas au milieu d'un terminal déjà ouvert.

### Serveurs MCP propres au bot

Ajoute un objet `mcpServers` dans le fichier JSON de chaque bot. Par exemple,
pour lancer un serveur stdio déjà installé dont le programme attend une
variable `API_TOKEN` :

```json
{
  "mcpServers": {
    "inventaire": {
      "command": "/usr/local/bin/mon-serveur-mcp",
      "args": ["--stdio"],
      "envFrom": {"API_TOKEN": "MON_TOKEN_INVENTAIRE"}
    }
  }
}
```

Dans le shell ou le compte qui lancera Botinuum, définis la variable
`MON_TOKEN_INVENTAIRE` par ton gestionnaire de secrets habituel. Le champ
`envFrom` associe des **noms** de variables, pas leurs valeurs. Une variable
requise absente annule le lancement. Les arguments du programme ne sont pas
un canal de secrets : ne mets pas de jeton dans `args` (les arguments de
ce programme resteraient visibles au système). Le lanceur transmet les
valeurs sélectionnées à l'environnement du moteur, y compris en profil
dédié ; elles ne figurent pas dans les arguments du moteur ni dans la
configuration MCP générée. Un processus exécuté sous le même compte
peut potentiellement lire cet environnement. Ceci n'est pas un coffre-fort.

Le nom du serveur est composé de lettres, chiffres, tirets et underscores.
`botinuum_todo` et le préfixe `btu_` sont réservés ; cette todo locale est ajoutée dans les deux
moteurs et ses outils sont utilisables sans approbation supplémentaire.
Un serveur propre au bot est un programme exécuté explicitement dans
le dossier de travail, pas une permission automatique sur ses outils.
Claude conserve les règles de permissions du moteur (et notamment les
règles déjà choisies en profil partagé). Codex configure la demande
d'approbation des outils des serveurs propres au bot ; un réveil sans
utilisateur ne l'accorde pas en son nom. Si tu veux autoriser explicitement
un outil dans les réveils autonomes, ajoute par exemple
`"allowedTools": ["list_items"]` à l'entrée de ce serveur. Seuls ces noms
exacts reçoivent une autorisation supplémentaire ; aucun wildcard.
Vérifie les effets réels de chaque outil avant de le sélectionner.
Botinuum refuse un nom de serveur
déjà présent dans le profil Codex, car le moteur fusionnerait les deux
configurations. Les réglages natifs et les plugins distincts du profil
restent en vigueur.
Pour Claude, les serveurs communs portent un nom natif généré
`btu_<nom>_<empreinte>` lié au dossier, à l'identité du bot et à la
configuration exacte du serveur. Une permission antérieure sur un serveur
natif homonyme ou une ancienne définition ne s'applique donc pas par erreur.
Le nom logique dans `bot.json` reste inchangé.


Seuls les serveurs MCP stdio sont pris en charge dans ce bloc commun.
Pour un serveur HTTP, conserve sa configuration native dans le profil
du moteur ou utilise volontairement un adaptateur stdio installé par toi.
Ce choix ne lance aucun service distant ni ne télécharge de programme.
Les serveurs MCP locaux héritent de la protection Landlock du lanceur
lorsqu'elle est activée. Ils peuvent cependant avoir leurs propres accès
réseau : `codexNetworkAccess` concerne le sandbox des commandes Codex et ne
constitue pas un pare-feu pour un serveur MCP. Ne sélectionne que des
programmes de confiance, avec les droits strictement nécessaires. Si tu
modifies un serveur pendant un chat ouvert, ferme puis rouvre le chat pour
appliquer les nouveaux paramètres : un redémarrage du serveur avec les
anciens secrets est refusé.

## Réveils automatiques, inspection et notifications

Configure les règles dans `bot.json` (voir [l’exemple complet](examples/bot.json)).
Chaque déclencheur contient un `type` (`schedule` ou `event`), un `prompt`
et, facultativement, `schedule`, `paused`, `preCheck`, `thread` et
`destination`. Un ancien déclencheur de type schedule sans bloc `schedule`
reste utilisable via cron externe ou appel direct : le planning intégré
ne l'exécute pas de lui-même.

```json
{
  "triggers": {
    "matin": {
      "type": "schedule",
      "prompt": "Examine les items ouverts. N'en ferme aucun.",
      "schedule": {"cron": "0 8 * * 1-5", "timezone": "UTC"},
      "preCheck": {"type": "todoOpen"},
      "thread": {"type": "new"},
      "destination": {"type": "notification"}
    },
    "signal": {
      "type": "event",
      "prompt": "Prépare une relecture.",
      "thread": {"type": "main"},
      "preCheck": {"type": "fileExists", "path": "pret"}
    }
  }
}
```

Insère uniquement le bloc `triggers` dans le fichier existant : garde
l'identité, le moteur, le profil et les autres réglages du bot.

```bash
botinuum bot automation validate --dir "$BOT"
botinuum bot automation list --dir "$BOT" --json
botinuum bot wake --dir "$BOT" --trigger matin --json
botinuum bot wake --dir "$BOT" --trigger signal --event-id reception-42 --json
botinuum bot list --root "$(dirname "$BOT")" --json
botinuum bot status --dir "$BOT" --json
botinuum bot history --dir "$BOT" --limit 10 --json
```

### Planning intégré à l’hôte

```bash
ROOT="$(dirname "$BOT")"
botinuum bot scheduler tick --root "$ROOT" --json  # une passe, lance les échéances dues
botinuum bot scheduler serve --root "$ROOT" --interval-seconds 10
```

Le planning lit les bots directement sous `ROOT`, sans serveur HTTP ni
nouveau runtime. Il utilise un cron à **cinq champs numériques en UTC**
(minute, heure, jour du mois, mois, jour de semaine). Le fuseau est UTC par
défaut et seul UTC est accepté : pas de noms de jours/mois, secondes,
macros `@daily` ou changement automatique heure été/hiver. Listes,
plages, pas (`*/15`) et dimanche 0 ou 7 sont pris en charge. Comme cron
Vixie, si les deux champs de jour sont restreints (aucun ne commence par
`*`), un seul des deux doit correspondre. Exemple : 8h UTC correspond à
9h à Paris en hiver et 10h en été.

- La première observation d'une nouvelle règle examine la minute UTC
  courante, sans rattrapage rétroactif. Ensuite `scheduler.json` conserve le
  curseur et l'échéance en attente par règle. Après arrêt de l'hôte, le
  planning rattrape seulement la dernière échéance manquée dans les sept
  derniers jours (pas une rafale de tours). Un recul de l'horloge ne rejoue
  pas les minutes déjà examinées.
- Si le bot est occupé, l'échéance en attente est conservée et les autres
  occurrences de cette règle coalescent. Quatre workers au plus exécutent
  des bots distincts ; un bot ne peut jamais exécuter deux sessions à la
  fois. Le planning identifie une échéance par son déclencheur et son
  horodatage UTC. Une échéance déjà journalisée, même échouée ou interrompue,
  n'est pas rejouée automatiquement. `tick` indique `finished` si la tentative
  est journalisée ; le statut réel (`succeeded`, `skipped`, erreur…) se trouve
  dans `bot history`. Une erreur avant admission conserve l'échéance.
  Les publications de fichiers (état, entrée, journal et boîte de livraison)
  sont atomiques et synchronisent le fichier puis son dossier sur Unix.
  Utilise un système de fichiers local qui respecte fsync et les verrous ;
  un refus de synchronisation empêche d'admettre un nouveau tour. Ce
  mécanisme ne garantit pas les effets métier exactement une fois en cas
  d'arrêt machine ou d'échec du moteur.
- Ne lance pas un cron externe et le planning embarqué sur la même règle.
  Les anciennes commandes `bot wake` pour cron externe restent valides,
  mais ne possèdent pas l'identité d'une échéance du planning interne.
  Les fichiers de contrôle `scheduler.json` et `automation-control.json`
  sont gérés par Botinuum : ne les supprime pas pour forcer un réveil.
- `serve` doit tourner sous le compte déjà connecté au moteur ; quand WSL
  est arrêté, il ne tourne pas. Pour des bots autonomes PC éteint, utilise
  une machine Linux toujours allumée. Le service n'est jamais installé ou
  démarré automatiquement.

Exemple de service systemd utilisateur (optionnel, Linux/WSL avec systemd
actif ; adapte le chemin du binaire, du dossier et du moteur) :

```ini
[Unit]
Description=Planning Botinuum

[Service]
Type=simple
ExecStart=%h/.cargo/bin/botinuum bot scheduler serve --root %h/bots-botinuum
Environment=PATH=%h/.local/bin:%h/.cargo/bin:/usr/local/bin:/usr/bin:/bin
Restart=on-failure
RestartSec=10

[Install]
WantedBy=default.target
```

Enregistre-le dans `~/.config/systemd/user/botinuum-scheduler.service`,
puis, seulement après avoir testé les règles et voulu activer leurs
réveils, utilise `systemctl --user daemon-reload` et
`systemctl --user enable --now botinuum-scheduler`. Vérifie
`journalctl --user -u botinuum-scheduler`. Un service utilisateur ne
garantit pas le démarrage d'une distribution WSL arrêtée. Un compte partagé
doit réutiliser le même HOME, PATH et éventuels CLAUDE_CONFIG_DIR/CODEX_HOME.
Le paramètre global `--db` désigne la même base pour tous les bots du
planning, avec leurs IDs de liste respectifs ; préfère les bases par défaut
pour les bots protégés (work/items.sqlite).

### Pause, préconditions et essai immédiat

```bash
botinuum bot automation pause --dir "$BOT" --trigger matin
botinuum bot automation resume --dir "$BOT" --trigger matin
botinuum bot automation pause --dir "$BOT"   # tout le bot
botinuum bot automation resume --dir "$BOT"  # ne réactive pas les règles individuellement en pause
botinuum bot automation run --dir "$BOT" --trigger matin --json
botinuum bot automation run --dir "$BOT" --trigger matin --ignore-precheck --json
```

La pause s'applique aux **nouveaux réveils automatiques**, même pendant un
tour actif ; le travail déjà admis se termine. Elle n'efface ni règle ni
session. `bot wake --json` renvoie un statut `paused` (code non nul) sans
lancer le moteur ; un bot occupé renvoie `busy` (code non nul). Le relais
local conserve ces événements en file sans consommer leurs tentatives.
Pour le planning, la pause supprime l'échéance en attente et ignore les
minutes couvertes par la pause ; `resume` redémarre à la minute suivante.
Un `paused: true` dans bot.json définit la pause initiale, les commandes
pause/resume enregistrent des dérogations durables dans le fichier de
contrôle. Utilise ces commandes, pas une édition manuelle, pour suspendre
ou reprendre une règle. L'essai explicite `automation run` ou une relance
d'historique ne dépend pas de la pause automatique : ils restent des actes
du propriétaire. Seul l'essai immédiat accepte `--ignore-precheck`, et le
journal conserve `precheck.decision = bypassed` pour cet essai seulement.
Pour une règle événement, fournis également `--event-id` (un nouvel ID
pour un nouvel essai), éventuellement `--event-data`.

Préconditions disponibles :

- `{"type":"todoOpen"}` : au moins un item ouvert pour ce bot, sans création
  de base si elle n'existe pas.
- `{"type":"fileExists","path":"pret"}` : un fichier ordinaire nommé pret
  dans le dossier de travail (work/ en mode protégé). Chemin relatif sans lien.
- `{"type":"command","command":"/usr/bin/test","args":["-f","pret"],"timeoutSeconds":5}` :
  commande du propriétaire, sans shell implicite ni interpolation des
  données. Code 0 = lancer, code 1 = ignorer (`skipped`), tout autre code,
  signal, erreur de lancement ou délai = `precheck_error`.
  Délai de 1 à 300 secondes (30 par défaut). Le rapport du pré-check
  journalise la décision, le code, le statut et les deux sorties limitées
  à 8 Kio chacune ; ne fais pas afficher des secrets à tes vérifications.
  Un petit processus superviseur séparé applique le délai même si le
  lanceur du réveil disparaît, arrête le groupe de processus Unix et
  libère le verrou. Les descendants détachés volontairement dans un autre
  groupe ne peuvent pas être arrêtés de manière fiable, mais ne reçoivent
  pas le verrou du bot ; ne détache pas de processus dans ces scripts.
  Aucun de ces checks n'appelle de modèle par lui-même.

Les commandes de vérification et de livraison s'exécutent avec le profil,
le dossier de travail et les protections du bot via le même lanceur
(Linux/WSL ou Unix compatible). Les profils dédiés ne récupèrent pas
l'environnement utilisateur ; les profils partagés le récupèrent. Landlock
protège les écritures, pas les lectures ni le réseau. Confirme seulement des
scripts et arguments de confiance ; héberge tes scripts hors des dossiers
modifiables par le bot si leur contenu doit rester immuable.

### Événements et relance avec l’entrée d’origine

Botinuum avertit sur stderr quand un événement lance un bot en profil
partagé. Ce bot utilise les outils et réglages habituels de l'utilisateur.
Choisis un profil dédié pour les événements externes. Un script ou service
de confiance appelle `bot wake` avec le nom configuré et un ID externe
stable. `--event-data fichier.json` permet de transmettre un petit objet
JSON (16 Kio maximum), séparé de la consigne et omis de `runs/` et de la
sortie de réveil. Rejouer le même ID sur le même déclencheur renvoie
`duplicate` après un succès ou un saut. Après un échec connu, l'appel
événement peut être réessayé (livraison au moins une fois ; le modèle
peut avoir déjà effectué une partie du travail malgré un échec). En cas
de journal `running` abandonné, le
résultat est incertain : aucun replay automatique du moteur. Les événements
ne sont pas ajoutés à la file des conversations manuelles ; le service
appelant doit conserver les événements refusés pour pause/occupation.
Le cœur n’expose aucun endpoint HTTP. Pour GitHub et GitLab (y compris les
instances auto-hébergées), voir le [relais HTTP optionnel](relay/README.md).

```bash
botinuum bot history --dir "$BOT" --json
botinuum bot automation retry --dir "$BOT" --run-id UUID_DU_REVEIL_ECHOUE --json
```

Les nouvelles exécutions configurées conservent une copie privée séparée
des données d'événement, de l'horodatage original et de la base todo dans
`automation-inputs/<uuid>.json` (hors work/ si protégé). La relance explicite
d'un échec ou d'une interruption utilise cette copie, le même fil et la
règle actuellement configurée (pas une ancienne commande de vérification
ou de livraison retirée depuis). Le modèle reçoit l'horodatage original UTC
et les données originales comme données non fiables. Une nouvelle ligne
de journal conserve `retry_of`. Un échec déjà relancé ne peut pas être
relancé une seconde fois par le même ID : relance le nouvel échec s'il le
faut. Les anciens journaux sans copie d'entrée ne sont pas relançables par
ce mécanisme. Vérifie les effets éventuellement déjà produits avant toute
relance d'une interruption : pas de garantie exactement-une-fois. Aucun
payload ni résultat n'est purgé automatiquement ; ces fichiers privés
ne doivent pas être versionnés ou partagés.

### Fils de travail et destinations des résultats

`thread` choisit le fil dans lequel le moteur s’exécute :
`{"type":"main"}` (défaut), `{"type":"existing","name":"audit"}`
(fil créé et non archivé), ou `{"type":"new"}` (nouveau fil auto-UUID à chaque
exécution ; une relance reprend le fil original).

`destination`, indépendante du fil d'exécution, est facultative :

- `{"type":"thread","thread":"main"}` : place le résultat dans la boîte du
  fil destinataire ; `bot chat results --dir "$BOT" --thread main --json`.
  Aucune nouvelle session ni tour moteur n'est créé. Les résultats
  apparaissent dans cette boîte Botinuum, pas dans le transcript natif du
  moteur destinataire.
- `{"type":"notification"}` : notification locale persistante.
  `bot automation deliveries --dir "$BOT" --notifications --json` les
  affiche ; un client ou script peut lire ce flux. Aucun service de push ou
  destinataire externe n'est activé par défaut.
- `{"type":"external","command":"/home/moi/bin/livrer-rapport","args":["fil-review"],"timeoutSeconds":10}` :
  un adaptateur explicitement choisi par le propriétaire reçoit un objet JSON
  sur stdin (run_id, bot_id, trigger, source_thread, completed_at_unix, response),
  et confirme avec un code de sortie 0. À lui d'envoyer vers le fil externe
  approprié. Aucune intégration Slack/Discord/Telegram implicite ; pas de
  commande construite à partir du texte produit par le modèle, qui est une
  donnée non fiable. Utilise run_id comme clé d'idempotence de ton adaptateur.

```bash
botinuum bot automation deliveries --dir "$BOT" --json
botinuum bot automation retry-delivery --dir "$BOT" --run-id UUID --json
```

La livraison conserve le résultat (32 Kio maximum) et son propre état
(`pending`, `sending`, `delivered`, `failed`) dans
`deliveries/<uuid>.json`, avec boîte locale sous
`deliveries/threads/<fil>/` ou `deliveries/notifications/`.
Elle n'est exécutée qu'après le succès du modèle ; une erreur de
livraison ne transforme pas le réveil en échec ni ne relance le modèle.
Après interruption sur `sending`, l'effet externe est inconnu. Une
relivraison est une décision explicite et peut répéter un effet externe ;
elle réutilise le même run_id sans appeler le moteur. Les résultats locaux
sont déposés de façon idempotente. Inspecte les états avant de relivrer.
Les destinations, commandes et résultats sont privés, hors work/ en
mode protégé. Ne mets pas de secret dans les arguments ou la réponse.

L'ancien [script wake-and-notify.sh](examples/wake-and-notify.sh) reste
disponible pour les appels externes : il relaie uniquement le résumé
terminal du réveil (sans prompt, réponse, payload ou sorties stdout/stderr
du pré-check). Il nécessite `jq` si un notificateur est configuré. Place
script et notificateur hors des dossiers modifiables par le bot.
`bot run --json` inclut toujours la réponse du chat manuel ; aucune réponse
de modèle n'est incluse directement dans `bot wake --json` ou `runs/`.

```bash
BOTINUUM_NOTIFY="$HOME/.local/bin/mon-notificateur" \
  sh examples/wake-and-notify.sh --dir "$BOT" --trigger matin
```

### Proposer une automatisation dans le chat

Demande par exemple au bot « prépare un réveil à 9 h UTC les jours ouvrés
pour examiner mes items ». L'outil MCP scoped `propose_automation` fabrique
**uniquement un brouillon** dans `work/automation-proposals/` (racine en mode
non protégé). Le modèle peut proposer la règle et présenter son UUID, mais
ne peut ni la publier via cet outil ni l'exécuter. Ferme le chat, puis :

```bash
botinuum bot automation-proposal list --dir "$BOT"
botinuum bot automation-proposal preview --dir "$BOT" --id UUID
# Relis le déclencheur, le pré-check, le fil et la destination exacts.
botinuum bot automation-proposal apply --dir "$BOT" --id UUID --expect REVISION
# Pour rejeter au lieu d'appliquer :
botinuum bot automation-proposal reject --dir "$BOT" --id UUID --expect REVISION
```

L'empreinte SHA-256 affichée dans `revision` lie le brouillon et le bot.json
à cet instant. Toute modification exige un nouvel aperçu. Une proposition
ne remplace jamais un déclencheur existant. `apply` enregistre la règle,
sans lancer de commande ni de modèle (le planning en service pourra ensuite
l'exécuter lors d'une échéance). La confirmation porte aussi sur les
commandes futures incluses dans la règle. Seuls Claude/Codex ouverts par
Botinuum disposent de ce MCP scoped ; l'ancien serveur todo autonome
conserve ses six outils. Les bots protégés ne peuvent pas écrire bot.json
via leurs propres commandes : c'est la garantie Landlock. Le mode non
protégé reste coopératif et ne prive pas un processus disposant des droits
du même utilisateur de ses capacités de modification du disque.

## Recette sur ta machine

1. Réinstalle depuis la racine du dépôt avec `cargo install --path . --locked`
   (et `cargo install --path crates/relay --locked` si tu utilises le relais).
2. Crée un dossier Codex et un dossier Claude avec des IDs distincts. Fais
   deux réveils par moteur comme ci-dessus, puis modifie SOUL.md et vérifie
   que le deuxième journal reprend le même identifiant et que la todo est
   écrite. Vérifie replace dans un dossier Codex neuf.
3. Reprends les triggers de l’exemple en gardant ton ID et ton moteur.
   Réveille signal sans fichier pret : attends skipped et aucun appel
   au moteur. Crée le fichier dans le dossier de travail (work/ si protégé),
   puis déclenche avec un **nouvel** ID. Renvoie ce nouvel ID : attends duplicate.
4. Demande une automatisation au bot dans son chat, ferme puis prévisualise,
   confirme et inspecte la règle. Essaie une précondition qui échoue, puis
   la dérogation ponctuelle (si tu souhaites consommer un tour modèle).
5. Pour tester le planning sans appels accidentels, utilise un bot de test
   avec un pré-check qui retourne 1 et un cron `* * * * *`. Lance une passe,
   vérifie son échéance et skipped, puis mets la règle en pause. Quand tu
   le souhaites, teste un tour réel et sa destination, puis réactive un
   horaire normal. N'active jamais un planning de test à répétition sur un
   modèle payant sans le vouloir.

## Rétention par bot

```bash
botinuum --bot revue prune --days 30             # aperçu uniquement
botinuum --bot revue prune --days 30 --json      # aperçu avec les identifiants
botinuum --bot revue prune --days 30 --apply     # suppression définitive dans la base active
```

La durée est exprimée en jours de 24 h à partir du passage à `done`, pas de la création. Seuls les items terminés depuis au moins cette durée sont éligibles, dans la liste choisie. Rouvrir un item le protège ; le terminer à nouveau redémarre le délai. Les identifiants purgés ne sont pas réattribués. La CLI ne planifie aucune purge et ne modifie pas les sauvegardes.

## Tests

`cargo test --workspace --locked` teste les deux packages. Les tests de la CLI couvrent l’état, isolation par bot, persistance, rétention, contexte et écritures concurrentes. Le parcours du lanceur utilise un faux exécutable Claude : deux réveils, soul modifiée, todo accessible et même ID de session. Le lanceur Codex est testé avec un faux serveur JSON-RPC (création, reprise, mission actualisée et refus de changer le moteur). Le comportement des modèles se valide séparément avec les essais ci-dessus.

La CI actuelle installe les versions natives épinglées Claude Code
2.1.353 et Codex CLI 0.149.0. Elle contrôle le formatage, Clippy, toute
la suite Rust avec Landlock exigé, puis lance des fournisseurs simulés
sur loopback uniquement : création guidée sans outils, reprise
native/réveil avec modèle/effort actualisés, compétences et MCP propres au
bot, autorisation explicite des outils MCP, proposition d'automatisation
dans le chat avec confirmation propriétaire, réveil par planning réel,
pré-check et livraison dans un fil distinct, et aller-retour sur un bot
protégé entre Claude et Codex avec les identifiants de session conservés.
Les tests Rust couvrent également la pause pendant un tour, la concurrence
du planning et la reprise après interruption, les délais de commande,
l'entrée originale lors d'une relance, et la relivraison indépendante.
Les scripts Python sous `tests/` servent uniquement à piloter ces essais
de CLI natives ; aucun runtime Python n'est requis pour Botinuum.

Vérification de la v0.7.0 : 29 tests Rust, avec le relais relié au
binaire cœur compilé, et contrôles de format et Clippy. Le vrai binaire
Claude Code 2.1.258 a aussi effectué deux réveils en mode partagé puis deux
en mode dédié, protection Landlock désactivée pour ce dernier essai. Un
serveur simulant le modèle sur `localhost` a demandé la création puis la
terminaison d’un item ; les deux profils ont conservé le même ID de session
entre leurs deux réveils et transmis le nouveau `SOUL.md`. Aucun vrai modèle
ni abonnement utilisé. L’essai de ton compte et de ses politiques WSL
reste la validation finale.

Vérification de la v0.4.0 : 16 tests Rust. Le test supplémentaire ci-dessous
a aussi passé avec le vrai binaire Codex CLI 0.120.0 et un serveur de modèle
simulé sur `localhost` (sans clé ni appel facturé). Il vérifie deux réveils
par mode, l’historique repris, `AGENTS.md`, `SOUL.md` actualisé et le remplacement
des instructions de base en mode `replace`. Il ne valide ni le comportement
d’un vrai modèle, ni le cron ou la connexion SSH de ton poste.

```bash
cargo build --locked
python3 tests/codex_smoke.py target/debug/botinuum
```

### Questions, attentes externes et décisions

Dans un chat Botinuum, un bot peut utiliser les outils MCP `ask_task` et
`wait_external` avec l'identifiant d'un item de sa todo, un texte et un contexte
de reprise facultatif. Le fil n'est pas choisi par le modèle : il est fourni au
serveur MCP par le lanceur. Ces deux attentes restent distinctes de `todo` et
`done` (les anciennes listes d'items restent compatibles). Une tâche en attente
ne peut pas être terminée avant résolution. `list`/`show` et leurs équivalents MCP exposent aussi le champ facultatif `waiting` (question ou motif externe et fil), sans modifier les états historiques. Le bot peut lever **seulement**
son attente externe avec `resolve_external` (UUID d'attente), quand l'événement
est vérifié ; il n'existe pas d'outil MCP pour répondre au nom du propriétaire.

```bash
# Voir les attentes, et toutes les décisions de bots explicitement sélectionnés
botinuum bot task list --dir "$BOT"
botinuum bot decisions --dir "$BOT" --dir "$AUTRE_BOT"
# Prévisualiser la question et sa révision exacte
botinuum bot task preview --dir "$BOT" --id "$QUESTION_UUID"
botinuum bot task answer --dir "$BOT" --id "$QUESTION_UUID" \
  --expect "$REVISION" --text 'Oui, applique uniquement A.'
botinuum bot task history --dir "$BOT" --item 3
```

La réponse est enregistrée dans la file protégée du **fil d'origine** avant de
fermer l'attente. Si le bot est occupé, elle attend la fin du tour. Un nouvel
appel avec le même UUID et la même réponse ne crée pas de deuxième message ;
une réponse différente à cette question déjà soumise est refusée. Une question issue d’une session native mémorise son UUID ; si la session a été réinitialisée ou le moteur remplacé, la réponse est refusée plutôt que d’être envoyée dans un nouveau contexte. Restaure le fil d’origine ou abandonne la question via `bot task dismiss --dir "$BOT" --id "$QUESTION_UUID" --expect "$REVISION"`. La réinitialisation normale refuse un fil ayant des tâches en attente dans sa todo sélectionnée. Après un
arrêt du lanceur, `bot chat drain --dir "$BOT"` reprend les entrées en attente,
y compris le cas où l'inscription en file a réussi mais où la fermeture de
l'attente n'a pas été validée. Un tour déjà réservé dont les effets sont inconnus
n'est pas rejoué automatiquement : consulter `bot chat queue` et, si nécessaire,
relancer explicitement via `bot chat retry` (risque d'effets déjà appliqués).
L'historique de la tâche indique l'état de la soumission initiale, les tentatives
supplémentaires restant visibles dans la file. Ne stocke pas de secrets dans les
questions, le contexte ou les réponses.

La boîte de décisions agrège les questions non répondues et les propositions
d'automatisation encore à confirmer (avec fil source pour les nouvelles
propositions). Les permissions natives restent présentées et décidées dans
le terminal Claude/Codex : la boîte indique le fil natif actif avec statut de
permission **inconnu**, elle ne prétend pas détecter une demande en temps réel.
Les aperçus de changement de moteur sont sans état en mémoire et ne constituent
pas des demandes en attente. En profil non protégé, un processus du même
utilisateur peut modifier les données locales : le cloisonnement est coopératif.
En profil protégé, les questions dans `work/items.sqlite` sont des données du
bot, jamais une preuve d'approbation humaine ; les réponses autorisées dans la
file du propriétaire restent sous Landlock hors de `work/`.

### Réattribuer une tâche à un autre bot (sur le même hôte)

Le propriétaire choisit le bot destinataire et son fil existant. Ce parcours
ne donne pas à un bot le contrôle d’un autre bot : aucun outil MCP ne valide
un transfert à la place du propriétaire. La source doit être au repos, sans
messages pendants ni question/attente active pour cette tâche. Le destinataire
peut être occupé (sa file durable recevra le réveil). Précise les bases si elles
ne correspondent pas aux chemins par défaut du lanceur.

```bash
# Aperçu : inclut titre, notes, dernière note, historique des attentes,
# réponses confirmées à ces questions et résumé explicite à relire.
botinuum --db "$A/work/items.sqlite" bot transfer preview --dir "$A" --item 3 \
  --to "$B" --destination-db "$B/work/items.sqlite" --thread revue \
  --handoff-file passation.md
# Après relecture exacte, reprend les mêmes arguments et la révision affichée.
botinuum --db "$A/work/items.sqlite" bot transfer apply --dir "$A" --item 3 \
  --to "$B" --destination-db "$B/work/items.sqlite" --thread revue \
  --handoff-file passation.md --expect REVISION
```

La passation (fichier UTF-8 facultatif, 16 Kio) est humaine et relue. Les
transcripts natifs, identifiants de session source, mémoires, secrets du
profil et fichiers **ne sont pas copiés**. Vérifie le contenu de l’aperçu et
retire les informations non destinées au second bot. Une tâche déjà associée
à un worktree n’est pas automatiquement déplacée : ne perds pas des fichiers
non commités ; confie plutôt une nouvelle tâche de reprise avec son contexte.

Botinuum journalise l’intention avant toute importation, réserve l’item source
(visible, non modifiable pendant le transfert), importe la tâche avec un reçu
SQLite idempotent chez le destinataire, marque la source comme transférée et
termine par un réveil de file à UUID stable. L’item importé reste explicitement
non actionnable tant que le réveil n’est pas durablement accepté ; une coupure
entre la file et l’activation est réconciliée avant de lancer le moteur. Le nouvel item contient le contexte
et l’historique exporté ; le fil destinataire reste une session de ce bot. La
source n’est pas rouverte implicitement. En cas de coupure, corrige le problème
puis reprends le même identifiant :

```bash
botinuum bot transfer list --dir "$A"
botinuum bot transfer resume --dir "$A" --id UUID_TRANSFERT
botinuum bot chat queue --dir "$B" --json
```

Une reprise ne duplique pas un reçu ou un réveil déjà accepté. Si le moteur a
été interrompu après réservation d’un message, les mêmes règles que `bot chat
retry` s’appliquent (effets réels éventuellement inconnus, pas de réexécution
automatique). Le dossier de contrôle `transfers/` garde l’intention et la
passation, séparément des items et de leur purge. Les bots protégés n’y ont pas
accès en écriture ; en profil non protégé, le même utilisateur Unix n’est pas
une frontière de sécurité. Ce n’est pas un protocole de transfert distribué.

### Worktrees de tâches de code
Le propriétaire peut rendre des dépôts locaux disponibles à un bot en déclarant
des **alias explicites** dans son `bot.json` (aucun dépôt n'est ouvert par défaut) :

```json
{
  "worktreeRepositories": {
    "backend": "/home/moi/projets/backend"
  }
}
```

Ajoute cette propriété à la configuration existante, avec les chemins absolus
réels (Linux/WSL, sans liens symboliques). L'alias autorise le bot à préparer
un clone Git **local isolé**, et à lancer un autre fil du même bot pour un item
de ce dépôt. Aucun accès à un autre bot ou à un dépôt arbitraire.
Sur un bot protégé, tout est sous `work/project-worktrees/` : le dépôt source
reste hors des droits d'écriture du moteur. Git ne crée ni hardlinks ni
alternates vers celui-ci, n'utilise pas ses hooks/templates ni la configuration
Git globale. Aucun push/fetch réseau n'est effectué, et le remote local est
retiré pour éviter un push accidentel. La première préparation crée un clone
bare par alias, à partir de l'état commité du dépôt source ; les worktrees
distincts partent du HEAD de ce clone. Les modifications non commitées dans le
dépôt source ne sont pas importées. Le clone n'est pas resynchronisé
automatiquement (le propriétaire peut gérer sa base et ses remotes
explicitement). Les filtres Git locaux et les redirections de configuration
non reconnues sont refusés lors de la préparation d'un nouveau checkout.

Exemple CLI, avec un numéro d'item déjà présent dans la todo :

```bash
botinuum bot worktree prepare --dir "$BOT" --item 42 --repo backend --json
botinuum bot worktree open --dir "$BOT" --item 42
botinuum bot worktree list --dir "$BOT" --json
botinuum bot worktree show --dir "$BOT" --item 42 --json
# Reprendre le même fil via un réveil manuel ou le terminal natif :
botinuum bot run --dir "$BOT" --thread task-wt-42 --prompt "Relis ce travail"
botinuum bot worktree open --dir "$BOT" --item 42
```

Dans une session Botinuum, le bot peut appeler l'outil MCP
`prepare_worktree(item, repo, prompt?)`. Il choisit l'alias et l'item : le
lanceur retrouve le même worktree pour le même item ou crée un checkout distinct
sur une branche `botinuum/item-42`. Un `prompt` optionnel permet de déléguer
automatiquement le travail à un autre fil natif du même bot : la demande est
persistée dans le workspace, puis promue sous les verrous du lanceur après le
tour en cours (après fermeture du terminal natif s'il est ouvert). Le
propriétaire peut aussi passer `--prompt` à `bot worktree prepare`. Une seule
délégation initiale est acceptée par item ; les compléments utilisent
`bot chat send --thread task-wt-42`. Les demandes après le début du drain
attendent le prochain drain/réveil ; si le bot est en pause, la demande reste
en attente jusqu'à reprise. `bot chat drain` récupère une demande non promue
après un arrêt. L'UUID stable de délégation apparaît dans `worktree show --json`
et dans `chat queue --json` après admission ; une tentative échouée ou au
résultat incertain ne repart jamais automatiquement. `chat retry --id UUID`
reste la relance explicite (risque d'effets déjà appliqués).

L'ouverture/reprise utilise les profils, les permissions et la protection
existants, la même todo et mémoire du bot. Pour Codex, la racine d'écriture
supplémentaire est le clone Git local nécessaire aux index et commits, pas
le dépôt source. La liaison entre fil et worktree est enregistrée dans les
métadonnées protégées du fil ; un remplacement de chemin ou de dépôt n'est pas
accepté silencieusement. Le chemin exact est visible dans `worktree show` et
le fil possède son propre historique. Il s'agit d'une délégation **séquentielle**
au même moteur, sans nouveau runtime ni exécution parallèle au bot occupé.

Aucune suppression/force-reset de worktree n'est automatique, même après
prune ou transfert d'une tâche. Les modifications restent consultables sur
disque. Si une préparation échoue, elle conserve sa liaison et les éventuels
fichiers Git pour diagnostic ; réessaie avec le même alias. Le mode
non protégé est coopératif et le bot conserve les droits OS de son profil
habituel. Landlock protège les écritures, pas la confidentialité des lectures.
Les dépôts locaux doivent avoir au moins un commit et être confiés au bot
par le propriétaire ; les filtres Git/LFS et sous-modules réseau ne sont
pas initialisés automatiquement. Sur un ancien noyau WSL 5.15, d'éventuelles
limitations Git liées aux renames entre dossiers restent à vérifier.

## Licence

[MIT](LICENSE).

## Import d’un bot Orca

[Procédure d’import sélectif d’un dossier d’export relu](docs/import-orca.md) : aperçu, confirmation, nouveau bot et horaires en pause.
