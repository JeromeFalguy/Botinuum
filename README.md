# Botinuum

*Tes bots gardent le fil.*

Une file persistante par bot. L’item appartient au bot, pas à une session Herdr, ni à une conversation du modèle. Tu peux reprendre la liste depuis un autre terminal du même WSL. Cette version est locale : Python 3.9+ et SQLite fourni par Python, sans framework, serveur, LLM embarqué ni dépendance à Herdr. La commande a été renommée de `bot` à `botinuum` ; le chemin de base SQLite ne change pas pour les utilisateurs du prototype.

## Démarrer dans Ubuntu WSL

Depuis le dossier décompressé, avec `glab` installé et déjà authentifié sur ton GitLab :

```bash
./botinuum gitlab-prepare --host gitlab.example.com
./botinuum list
./botinuum show 1  # remplace 1 par l’identifiant affiché
./botinuum done 1  # après ta relecture, pas après celle du bot
./botinuum list --state done
```

Remplace l’hôte par le tien. Voir [glab auth login](https://docs.gitlab.com/cli/auth/login/) ou `glab auth status`. Pour un GitLab pro, utilise l’accès local approuvé par ton organisation. Le programme ne demande ni ne stocke de jeton. Il ne fait que des requêtes GET et ne ferme pas la tâche GitLab, ne publie pas de commentaire, n’approuve ni ne fusionne.

- `gitlab-prepare` complète jusqu’à **cinq items ouverts** par défaut (option `--limit`, de 1 à 10). Un nouveau passage, après un `done`, libère une place pour la MR suivante.
- Source : les MR ouvertes et non brouillons de ta **To-Do List GitLab**, pas toutes les MR de ton entreprise. Priorité heuristique : libellés prioritaires, demande de review ou assignation ; plus ancien d’abord à score égal. Les mots-clés dans les chemins font remonter des fichiers dans le brief, pas le score de la MR. Il ne déduit pas le risque de la taille seule.
- Pas de doublon pour une même instance, un même projet et une même MR. Un item terminé ne redevient pas ouvert à la prochaine lecture GitLab. Une nouvelle révision ne rouvre pas automatiquement l’item : la révision préparée s’affiche dans le brief. Utilise `reopen` pour remettre une carte en file ; recrée le brief si la branche a bougé.
- Le brief initial indique notamment révision, état du pipeline et fichiers à regarder. Il ne stocke ni les diffs ni le contenu source lors de cette lecture et ne prétend pas avoir analysé le code. L’état du pipeline ne distingue pas à lui seul un job manuel d’un job en attente.
- Les items et briefs restent dans SQLite. Par défaut : `${XDG_STATE_HOME:-$HOME/.local/state}/bot-items/items.sqlite`. Les notes que tu ajoutes peuvent contenir des informations privées ; n’ajoute pas de secrets. Un fichier importé est limité à 100 ko. Utilise une seule base locale, pas une base SQLite sur un partage réseau.

## Un bot sans GitLab

```bash
./botinuum --bot perso add --key livre-a-lire --title "Lire la spécification"
./botinuum --bot perso list --json
./botinuum --bot perso brief 2 --file brief.md   # utilise l’identifiant affiché
./botinuum --bot perso done 2
./botinuum --bot perso reopen 2
```

Pour appeler la CLI depuis Codex ou Claude Code avec tes droits habituels, voir [REVIEW-BOT.md](REVIEW-BOT.md). Rien ne démarre un agent tout seul. Pas de service distant ni de planification dans ce prototype. Le passage à `done` est une convention de workflow, pas un contrôle d’accès contre un autre processus du même utilisateur.

## Vérification

```bash
python3 -m unittest -v
```

Quatre tests de CLI passent sur un faux `glab` : cinq MR, ordre, limite et recharge après `done` ; conservation de l’historique ; file intacte sur erreur ; isolation entre bots, brief sans validation et refus des URL externes. Le parcours sur une vraie instance GitLab reste à vérifier.

Sources : [To-Do List GitLab](https://docs.gitlab.com/api/todos/), [Merge Requests API](https://docs.gitlab.com/api/merge_requests/), [glab api](https://docs.gitlab.com/cli/api/).
