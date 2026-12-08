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

Si le binaire n’est pas encore accessible, vérifie que `$HOME/.cargo/bin` est dans le PATH. Pour l’essayer sans l’installer : `cargo run -- --help`.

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

Claude Code **2.1.257+**, installé dans WSL et déjà authentifié, est nécessaire pour ce parcours. Les commandes de todo seules n’en dépendent pas. La première version du lanceur est locale : un bot, une session Claude persistante, des réveils manuels.

```bash
mkdir -p "$HOME/bots-botinuum"
botinuum bot init --id revue --dir "$HOME/bots-botinuum/revue"
botinuum bot run --dir "$HOME/bots-botinuum/revue" --prompt "Bonjour ! Quelle est ta mission ?"
```

Utilise un identifiant unique par bot : il sert aussi à sélectionner sa todo. Le dossier doit être neuf à l’initialisation. Modifie ensuite **SOUL.md** pour donner sa mission au bot, puis relance avec une autre demande. Exemple de validation sans accès à un dépôt de travail :

1. Dans `SOUL.md`, demande que le premier mot des réponses soit `PAPRIKA`. Au premier réveil, demande au bot de retenir le mot `LUCIOLE` dans la conversation et affiche la réponse.
2. Remplace la consigne `PAPRIKA` par `CUMIN`. Relance avec `--prompt "Quel mot t’ai-je demandé de retenir au premier réveil ?"`.
3. La réponse attendue commence par `CUMIN` et mentionne `LUCIOLE`. Dans `runs/`, vérifie deux réveils réussis (`start`, puis `resume`) avec le **même** identifiant. Ce test n’est pas lancé automatiquement : il utilise ta session Claude Code.

Le bot travaille dans son propre dossier. `AGENTS.md` porte le socle commun ; `CLAUDE.md` l’importe avec `@AGENTS.md`. À chaque réveil, Botinuum compose un fichier temporaire privé avec **SOUL.md**, la capacité todo et **MEMORY.md** (présentée comme des faits), puis le transmet à Claude via `--append-system-prompt-file`. Le drapeau `--system-prompt-snapshot off` lui demande de reconstruire le prompt à la reprise au lieu de réutiliser sa version initiale. Voir [les options Claude Code](https://code.claude.com/docs/en/cli-reference#system-prompt-flags).

`state.json` garde l’identifiant déjà réservé. Si une reprise échoue, elle ne démarre pas une autre conversation en silence. Si Claude échoue avant d’avoir créé sa conversation, l’ID réservé peut être inutilisable : vérifie que la première session existe dans Claude Code ou crée explicitement un nouveau bot de test dans un autre dossier. Le journal `runs/` garde dates, ID et statut, pas les messages ; l’historique de conversation reste chez Claude Code. Les droits et approbations sont ceux de Claude Code : Botinuum n’active pas de contournement des permissions et ses fichiers de consignes ne sont pas un contrôle d’accès.

Pas encore de cron, événements, pré-check ni file de réveils. Un lancement concurrent dans le même dossier est refusé. Exécuter le bot avec un modèle utilise ton accès Claude habituel.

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
en JSON-RPC local (stdio, aucun port réseau). À la création, une consigne
`developerInstructions` indique comment traiter le contexte du réveil. Botinuum
transmet la mission, la mémoire et la description de la todo dans un bloc
actualisé à chaque tour, distinct de la demande. Ce bloc n’est pas le prompt
système : changer `SOUL.md` ne réécrit pas les anciennes instructions ou
l’historique. Le thread est repris par son ID ; si la reprise échoue, une
nouvelle session n’est pas créée.
`AGENTS.md` est chargé directement par Codex. Les réveils Codex ne demandent pas
d’approbation interactive : le sandbox `workspace-write` autorise les écritures
dans le dossier du bot sans escalade. Pour permettre au bot de modifier sa todo,
passe toujours une base située dans ce dossier avec `--db`, comme ci-dessus.
Pour changer de moteur, crée un autre bot : une session existante n’est pas
convertible d’un moteur à l’autre.

## Rétention par bot

```bash
botinuum --bot revue prune --days 30             # aperçu uniquement
botinuum --bot revue prune --days 30 --json      # aperçu avec les identifiants
botinuum --bot revue prune --days 30 --apply     # suppression définitive dans la base active
```

La durée est exprimée en jours de 24 h à partir du passage à `done`, pas de la création. Seuls les items terminés depuis au moins cette durée sont éligibles, dans la liste choisie. Rouvrir un item le protège ; le terminer à nouveau redémarre le délai. Les identifiants purgés ne sont pas réattribués. La CLI ne planifie aucune purge et ne modifie pas les sauvegardes.

## Tests

`cargo test --locked` lance les tests d’intégration de la CLI : état, isolation par bot, persistance, rétention, contexte et écritures concurrentes. Le parcours du lanceur utilise un faux exécutable Claude : deux réveils, soul modifiée, todo accessible et même ID de session. Le lanceur Codex est testé avec un faux serveur JSON-RPC (création, reprise, mission actualisée et refus de changer le moteur). Le comportement des modèles se valide séparément avec les essais ci-dessus.

Vérification d’intégration de la v0.3.0 : deux réveils avec le vrai binaire
Codex CLI 0.120.0 et un serveur de modèle simulé sur `localhost` (sans clé ni
appel facturé). La requête du deuxième réveil contenait bien l’historique du
premier, les instructions d’`AGENTS.md` et le nouveau `SOUL.md`. Cela vérifie
le protocole et la persistance, pas la réponse d’un modèle sur ton abonnement.
