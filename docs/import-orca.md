# Copier un bot Orca vers Botinuum

L'import est volontairement hors ligne, sélectif et non destructif. Il crée **un nouveau bot**, ne modifie aucun fichier d'Orca et ne contacte ni Orca Cloud ni les forges. Le moteur, le profil et l'identifiant du nouveau bot sont choisis dans Botinuum. Aucun transcript, session, outil MCP, hook, script, compte, clé, connecteur ou autorisation n'est repris. Les textes de mission, mémoire et compétences peuvent eux-mêmes contenir des secrets ou des instructions : les relire et les nettoyer avant confirmation ; il ne s'agit pas d'un filtre de secrets automatique.

La [documentation d'import d'Orca](https://orca.dev/docs/bots/import) décrit son import **vers** Orca, non une CLI d'export vers d'autres produits. Le code du [partage V1 au commit acd1a24](https://github.com/stablyai/orca/blob/acd1a24e05287915a7cc3c5ffe336f4fda4c8603/src/main/bots/sharing/bot-package-export.ts) construit aussi un dossier temporaire et une archive de partage. Botinuum ne suppose pas qu'une version d'Orca propose un export local public, ni ne lit son stockage actif. Prépare un dossier de transfert ou fournis explicitement une copie du dossier de contenu de partage V1 déjà extrait, si tu en disposes. Botinuum n'extrait pas d'archive, n'utilise aucun lien de partage et ne récupère pas de paquet distant.

## Dossier préparé (format par défaut)

Copier uniquement les éléments relus d'un bot Orca vers un dossier indépendant (le chemin exact de son dossier dépend de l'installation et de l'hôte). Pour les horaires, relever le cron, le fuseau et le prompt via les paramètres d'Orca ou `orca automations list --json` / `orca automations show ID --json`, selon la [CLI Orca](https://orca.dev/docs/cli/automations). Ne pas copier la configuration brute. Construire `schedules.json` en reformulant les données ci-dessous. Aucun champ de chemin libre :

```text
orca-export/
  SOUL.md
  MEMORY.md
  skills/checklist/SKILL.md
  schedules.json
```

Les fichiers sont facultatifs selon les éléments disponibles et la sélection. `skills/` contient des dossiers nommés (lettres, chiffres, tirets, underscores), chacun avec un `SKILL.md` texte. Seul `SKILL.md` est copié, pas ses éventuels documents d'accompagnement, scripts ou fichiers cachés ; compléter manuellement les références nécessaires après relecture. Les liens symboliques/physiques sont interdits sur les documents, et les éléments sélectionnés sont bornés en nombre et taille. Utiliser du texte UTF-8 (64 Kio par document ; 64 Kio maximum pour mémoire fusionnée et compétences).

Exemple fictif `schedules.json` :

```json
[
  {"id":"review-utc", "name":"Test revue", "prompt":"Trier les MRs fictives", "cron":"0 8 * * 1-5", "timezone":"UTC"},
  {"id":"review-paris", "name":"Revue 9h Paris", "prompt":"Trier les MRs fictives", "cron":"0 9 * * 1-5", "timezone":"Europe/Paris"}
]
```

Seul un cron UTC valide entre dans `bot.json` (toujours `paused: true`). Les fuseaux non UTC/absents et expressions non équivalentes restent des données de revue manuelle dans `orca-import-manual.json`, sans déclencheur actif. Un horaire Paris 09:00 n'est pas un horaire UTC fixe à cause du changement d'heure ; ne pas convertir à partir du décalage d'aujourd'hui. On peut aussi utiliser un `rrule` au lieu du `cron` : seul un sous-ensemble exact est convertible (HOURLY avec BYMINUTE, DAILY avec BYHOUR/BYMINUTE, WEEKLY avec BYDAY/BYHOUR/BYMINUTE, sans clauses supplémentaires, UTC explicite). Les destinations externes ne sont pas reprises ; elles sont à revoir. Les pré-checks et événements sont à reconstruire explicitement.

## Aperçu et confirmation

```bash
mkdir -p ~/bots-botinuum
SRC="$HOME/orca-export"
BOT="$HOME/bots-botinuum/reviewer-test"
# Le profil dédié protège les fichiers de contrôle par défaut ; le moteur
# utilisera sa propre connexion. Pour un parcours local Orca-like, choisir
# explicitement --profile shared, avec les risques d'héritage habituels.
botinuum bot import-orca --source "$SRC" --dir "$BOT" --id reviewer-test \
  --agent claude --include mission,memory,skills,schedules
```

L'aperçu JSON contient les textes sélectionnés, les règles converties et les règles à revoir, ainsi qu'une `revision`. On peut exclure une catégorie via `--include` (par défaut les quatre), sélectionner des compétences par `--skill checklist` et des horaires par `--schedule review-utc` (options répétables). Refaire l'aperçu après chaque changement de sélection et relire le contenu exact avant d'appliquer. Par exemple :

```bash
botinuum bot import-orca --source "$SRC" --dir "$BOT" --id reviewer-test \
  --agent claude --include mission,memory,skills,schedules \
  --apply --expect-revision REVISION_REELUE
```

La confirmation échoue si les éléments sélectionnés, destination, profil ou moteur ne correspondent plus à l'aperçu. Publication atomique du nouveau dossier sans écrasement (Linux/WSL et Windows), aucun changement de l'original. Les éléments non sélectionnés ne sont pas copiés. Ne pas publier l'aperçu : il peut contenir des données privées.

Pour le format de contenu de partage Orca V1 déjà extrait, choisir `--format orca-sharing-v1` dans **les deux commandes**. Ce format est documenté par le [schéma V1 épinglé](https://github.com/stablyai/orca/blob/acd1a24e05287915a7cc3c5ffe336f4fda4c8603/src/shared/bots/sharing/bot-package.ts) : `dev.orca.bot-sharing/bot.json` avec `schemaVersion: 1`, `SOUL.md`, `skills/<name>/SKILL.md`, `memory/<topic>.md`. Le manifeste imbriqué canonique est requis ; la présence d’un `bot.json` à la racine est refusée pour éviter toute ambiguïté. Le manifeste transport éventuel n’est pas utilisé : il s’agit de fichiers explicitement fournis et relus, pas d’une vérification de signature ou d’intégrité de l’archive Orca. Seuls les noms déclarés sont repris ; les thèmes de mémoire sont réunis dans `MEMORY.md`. Les horaires RRULE suivent les mêmes contraintes de conversion, les destinations externes et fuseaux locaux restent à revoir. Aucun autre champ de configuration du partage n'est utilisé. Un format différent doit être préparé en dossier texte ci-dessus.

## Essai manuel : un seul bot de revue, données fictives

1. Garder Orca inchangé ; utiliser une copie exportée et nettoyée, sans vrai projet ni jeton. Confirmer l'aperçu puis inspecter `SOUL.md`, `work/MEMORY.md` (profil protégé) et `skills/`.
2. `botinuum bot automation list --dir "$BOT" --json` : les horaires compatibles sont en pause et aucune règle non compatible n'existe dans `bot.json`. Consulter `orca-import-manual.json` s'il existe.
3. `botinuum bot login --dir "$BOT"` pour un profil dédié (sur ton WSL, ton propre compte). Ce parcours peut utiliser ton modèle ; les tests automatisés n'utilisent aucun compte réel. Ne pas connecter de service externe lors du premier test.
4. Ajouter une MR fictive à la todo (`botinuum --db "$BOT/work/items.sqlite" --bot reviewer-test add --key demo-mr-1 --title 'Relire MR fictive'`), puis `botinuum bot run --dir "$BOT" --prompt 'Démonstration uniquement : propose un plan de revue pour la MR fictive de la todo, sans accéder à un dépôt ni effectuer de revue réelle.'`. En profil partagé non protégé Claude, choisir la base de todo avec `--db` aux deux commandes.
5. `botinuum bot chat open --dir "$BOT"` : vérifier mémoire, compétence, session et todo, puis quitter. Pour l'instant laisser les automatisations importées en pause. Quand le nouveau bot est prêt, arrêter le planning correspondant dans Orca (opération manuelle) avant de reprendre chaque déclencheur Botinuum explicitement via `bot automation resume --dir "$BOT" --trigger review-utc`.

Les tests utilisent des exports synthétiques, un faux moteur et le planificateur ; aucun bot Orca réel n'est lu.
