# Donner la todo Botinuum à un agent

Ajoute la consigne ci-dessous dans le prompt de ton bot ou dans le fichier d’instructions que ton agent lit. Adapte le chemin et le nom de liste. Pas besoin d’installer une extension. Le processus qui exécute les commandes doit avoir accès à la CLI et à la même base que toi.

## Injecter la capacité à chaque lancement

`botinuum bot run` injecte déjà ce bloc avec la mission et la mémoire du bot. Les étapes ci-dessous s’adressent à un autre lanceur ou à un agent démarré manuellement.

Dans ton lanceur, ajoute la sortie de cette commande aux **instructions de démarrage** d’un agent, avant la tâche du jour :

```bash
botinuum --bot mon-bot context
```

Utilise les mêmes options `--bot` et, si nécessaire, `--db` que pour la todo de ce bot. Le bloc contient la bonne commande avec les chemins absolus pour ce processus. Si l’agent tourne ailleurs, génère-le là où il exécutera la CLI. La commande ne lance aucun agent et ne charge ni n’affiche les items : l’agent lit sa todo à la demande. Pour un agent que tu démarres manuellement, tu peux aussi enregistrer ce bloc dans le fichier d’instructions qu’il lit.

## Consigne à copier

> Tu as une todo persistante via Botinuum. Exécutable : `/chemin/vers/le/binaire/botinuum`. Ta liste : `mon-bot`. Utilise toujours `--bot mon-bot` avant la commande. Commence par lire les items ouverts ; crée un item quand une action concrète doit rester à faire. La CLI ne connaît pas ton domaine : la collecte et le tri éventuels relèvent de tes propres consignes.
>
> Utilise `--json` pour lire les réponses. À la création, donne une clé stable pour la tâche et récupère l’identifiant `id` renvoyé. Si la clé existe déjà, l’item n’est pas modifié ; ne le recrée pas sous une autre clé pour contourner ce comportement.
>
> Une note peut expliquer quoi faire ou où regarder ; ne mets pas de secret dans les items. Si la tâche attend une validation humaine, laisse-la ouverte jusqu’à confirmation. Ne lance jamais `prune --apply` sans ordre explicite du propriétaire de la liste.

## Commandes de référence

Dans cet exemple, `botinuum` est dans le PATH. Sinon, remplace-le par son chemin.

| Besoin | Commande |
| --- | --- |
| Lire la todo | `botinuum --bot mon-bot list --json` |
| Créer une tâche | `botinuum --bot mon-bot add --key dossier-42 --title "Vérifier le résultat" --json` |
| Lire une tâche | `botinuum --bot mon-bot show 1 --json` |
| Enregistrer ou remplacer sa note | `botinuum --bot mon-bot note 1 --file note.md --json` |
| Marquer comme faite | `botinuum --bot mon-bot done 1 --json` |
| Rouvrir une tâche | `botinuum --bot mon-bot reopen 1 --json` |

Remplace `1` par l’identifiant réellement renvoyé. Le titre et la clé sont obligatoires pour `add`. `--url`, `--priority` et `--notes-file` sont facultatifs. `list --state all` inclut les items terminés.
