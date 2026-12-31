# Organiser ses bots et ouvrir la console locale

Botinuum reste une CLI Rust. Le tableau de bord embarqué réutilise la file des chats, les conversations persistantes et les validations du propriétaire. Il ne faut ni compte Botinuum, ni serveur Node, ni frontend à compiler.

## Registre explicite des bots

Crée un répertoire privé **en dehors** des dossiers de bots. L’inscription ne déplace ni ne modifie un bot existant. Les identifiants doivent être distincts ; ce sont les identifiants de `bot.json` (1–60 lettres, chiffres, tirets, underscores). Un registre ne découvre pas automatiquement les bots voisins.

```bash
mkdir -p -m 700 "$HOME/.config/botinuum"
ROSTER="$HOME/.config/botinuum/roster.json"
botinuum bot roster --file "$ROSTER" add --dir "$HOME/bots-botinuum/revue"
botinuum bot roster --file "$ROSTER" add --dir "$HOME/bots-botinuum/homelab"
botinuum bot roster --file "$ROSTER" folder --bot revue --name 'Travail/Revue'
botinuum bot roster --file "$ROSTER" favorite --bot revue --value true
botinuum bot roster --file "$ROSTER" list --json
botinuum bot roster --file "$ROSTER" search contrat --json
botinuum bot roster --file "$ROSTER" search '#42' --json
```

La recherche ignore la casse, porte sur l'ID/mission des bots et le titre/numéro des tâches des seuls bots inscrits (500 résultats au maximum). Un bot indisponible est explicitement signalé ; la recherche continue sur les autres. Le propriétaire peut également utiliser `--group` à la place de `--bot` pour classer un groupe, `--clear` pour enlever un dossier, et `--value false` pour enlever un favori. `remove --bot revue` retire l'inscription sans supprimer le bot ni l’historique. Le registre et son verrou sont privés (0600 sous Linux). Les racines des bots sont disjointes. Le moteur ne doit pas écrire dans ce registre.

Le registre utilise les bases habituelles de chaque bot. Si tu utilises déjà `--db` pour tous les bots **non protégés**, passe la même option globale à la console, la recherche et la commande de groupe. Pour les bots protégés, conserve la base dans `work/` de chaque bot, sans `--db` commun. Le profil partagé avec accès au même compte Unix reste coopératif : ces chemins et la protection des écritures ne constituent pas une isolation des lectures face à un processus du même utilisateur.

## Conversations de groupe (même hôte)

```bash
botinuum bot group create --file "$ROSTER" --id equipe-technique --member revue --member homelab
botinuum bot roster --file "$ROSTER" folder --group equipe-technique --name 'Travail'
botinuum bot roster --file "$ROSTER" favorite --group equipe-technique --value true

REQUEST_ID="$(cat /proc/sys/kernel/random/uuid)"
botinuum bot group send --file "$ROSTER" --id equipe-technique \
  --recipient revue --recipient homelab --request-id "$REQUEST_ID" \
  --prompt 'Quels points méritent mon attention ?' --json
botinuum bot group history --file "$ROSTER" --id equipe-technique --json
```

- Un groupe de 2 à 8 membres inscrits a un fil natif distinct par membre, réservé à cette conversation. Pour ce premier jet, la composition est fixe ; crée un autre groupe pour la modifier. Le propriétaire désigne un ou plusieurs destinataires de chaque tour. Les autres ne sont pas réveillés.
- Chaque tour et les identifiants de file de ses destinataires sont enregistrés durablement avant les appels. Seuls les messages du groupe et ses réponses réussies servent au contexte partagé. Aucune mémoire, mission, todo ou conversation privée d’un bot n'est copiée aux autres. Les bots peuvent évidemment choisir de divulguer des éléments dans leur réponse de groupe : ne partage que dans un groupe voulu.
- Relis `history` pour voir les réponses, l'état de chaque destinataire et les erreurs. 20 derniers tours, pagination avec `--before UUID` (curseur `next_before`) ; `show --request-id UUID` pour un tour précis. Limites explicites : 100 groupes, 1 000 tours par groupe, 8 Kio par message et extrait de réponse ; aucun effacement silencieux.
- Si un lancement est interrompu, conserve l'identifiant de requête : `botinuum bot group retry --file "$ROSTER" --id equipe-technique --request-id "$REQUEST_ID" --json` reprend les livraisons non traitées. Répéter `send` avec le même UUID et le même contenu est aussi idempotent. Aucun modèle n’est relancé automatiquement pour un message déjà réclamé, échoué ou au résultat incertain ; le journal l’indique. Les bots actifs peuvent recevoir le message en file sans interrompre leur tour ; consulte aussi `bot chat queue`. Les effets des agents ne peuvent pas être garantis exactement une fois.

## Premier jet : interface web locale

```bash
botinuum bot web --file "$ROSTER" --port 8787
```

Le terminal indique `http://127.0.0.1:8787` et un code d'accès aléatoire **temporaire**. Ouvre l'adresse dans ton navigateur, puis saisis le code. Sous WSL2, le transfert local de ports Windows doit être opérationnel ; aucun WSLg n'est nécessaire. Arrête le processus avec Ctrl+C ; un redémarrage génère un autre code. Ne partage pas ce code, ne le mets pas dans une URL ni dans un journal. Il ne reste que dans la mémoire de l'onglet ; un rechargement complet exige de se reconnecter.

La console est volontairement locale et légère : assets HTML/CSS/JS embarqués, polices système, pas de CDN ; le serveur HTTP réutilise Axum déjà présent dans le workspace. Elle écoute **uniquement** `127.0.0.1` ; il n'existe pas d’option de bind public. Les requêtes API exigent le code d’accès (Bearer), l'hôte local littéral est contrôlé, les origines différentes sont refusées, pas de cookie, pas de CORS permissif ni d'intégration dans une iframe. Les chemins de bot proviennent du registre, jamais d'un chemin fourni par la requête ; les aperçus et confirmations utilisent les opérations existantes. L'interface ne lance pas un shell arbitraire. Le code est imprimé une fois dans la console du propriétaire : ne redirige pas cette sortie vers un fichier ou un service de logs partagé.

La vue d’ensemble couvre les bots, groupes, dossiers et favoris ; tu peux rechercher et ouvrir un bot, choisir/créer un fil, envoyer un message, suivre la file persistante et consulter ton historique et tes tâches. La boîte des décisions affiche les questions et propositions persistantes (automatisations, mémoire) avec aperçu et confirmation de la révision exacte. Un envoi web en attente après un arrêt brutal est repris par le traitement de file (bouton « Reprendre la file » / CLI `bot chat drain`). Actualise pour suivre les nouveaux résultats ; la vue n’aspire pas les transcripts natifs. Elle montre les 60 derniers messages de file et tours, leurs statuts, ainsi que les résultats livrés aux fils et les 100 premières tâches (une tâche précise ouverte via la recherche est ajoutée à cette vue). Les transcripts complets, pièces jointes, relances au tour actif et formulaires natifs de permissions restent traités dans Claude Code / Codex, dans leur terminal. Tu peux reprendre le fil avec la commande affichée ; aucun TTY interactif n'est émulé et aucune permission native n'est inventée.

Les demandes d’autorisation signalées pendant un `bot chat open` apparaissent aussi dans `bot decisions` et dans la boîte des décisions web. Chaque carte indique le moteur, l’outil et le fil. L’autorisation ou le refus se fait dans le terminal qui affiche la demande. Claude Code 2.1.335 ou plus récent signale aussi les interruptions à la boîte. À la première ouverture, Codex propose de relire les hooks Botinuum pour ce profil. Tu peux aussi les retrouver dans `/hooks`. Les règles de confiance et les réglages de hooks du moteur s’appliquent.

Le premier jet visuel provient de la recherche réelle [UI UX Pro Max et des choix de conception](web-console-design.md). Les captures de validation utilisent uniquement des bots et tâches fictifs ; elles ne sont pas des données réelles de ton environnement.

## Bots sur une autre machine : SSH, sans ouverture du port web

Sur le serveur, avec le compte Unix propriétaire des bots et son authentification Claude/Codex :

```bash
botinuum bot web --file "$HOME/.config/botinuum/roster.json" --port 8787
```

Depuis ton poste (dans un autre terminal), crée un tunnel SSH sur une connexion que tu as déjà configurée. Remplace `moi@mon-serveur` par ton hôte :

```bash
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:8788:127.0.0.1:8787 moi@mon-serveur
```

Ouvre `http://127.0.0.1:8788` dans ton navigateur et utilise **le code affiché par le serveur distant**. Le tunnel transporte les chats, messages, décisions et résultats de ce serveur ; les moteurs tournent sur ce dernier. Si tu veux le terminal natif, connecte-toi par SSH avec le même propriétaire, puis lance la commande `botinuum bot chat open …` affichée dans la console. Il n'y a pas d'exposition de 8787 sur LAN/Internet, ni synchronisation automatique entre serveurs. Ne crée ni reverse proxy public ni tunnel accessible à d'autres utilisateurs ; l’authentification locale n'est pas conçue pour du multitenant ou de l'Internet public. Pour une séparation plus forte, utilise des comptes Unix dédiés. Le test automatisé transporte réellement un appel HTTP via un port local remappé (équivalent TCP de `ssh -L`), mais ne valide pas ta configuration SSH, WSL ou VPN personnelle.

## Validation

```bash
cargo fmt --all -- --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
# Avec les clients natifs épinglés par la CI, fournisseurs simulés localement :
python3 tests/group_smoke.py target/debug/botinuum --protect-control
python3 tests/group_web_native_smoke.py target/debug/botinuum --protect-control
# Test de navigateur (dépendances de test seulement) :
python3 -m pip install playwright==1.62.0
python3 -m playwright install chromium
python3 tests/web_browser_smoke.py target/debug/botinuum
```

Les tests ne sollicitent aucun compte ni fournisseur réel. Le parcours authentifié sur ton WSL, ton serveur distant et tes propres bots reste à valider avec tes autorisations habituelles.
