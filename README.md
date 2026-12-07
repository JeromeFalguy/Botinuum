# Botinuum

*Tes bots gardent le fil.*

Une petite CLI pour gérer une liste d’items persistante par bot. L’agent choisit quoi ajouter ; Botinuum stocke et affiche la liste. Pas de connexion GitLab, pas de framework, pas de compte, pas de lancement d’agent.

## Prise en main

Depuis Ubuntu WSL, avec Python 3.9+ et son module SQLite :

```bash
./botinuum --bot revue add --key t42 --title "Vérifier le contrat"
./botinuum --bot revue list
./botinuum --bot revue show 1  # utiliser l’identifiant affiché
./botinuum --bot revue note 1 --file note.md
./botinuum --bot revue done 1
./botinuum --bot revue list --state done
./botinuum --bot revue reopen 1
```

- Chaque agent peut définir `BOTINUUM_BOT` dans son environnement, puis appeler la CLI sans répéter `--bot`. L’option `--bot` l’emporte ; sinon la liste par défaut est `default`.
- Une même clé dans une même liste ne crée pas de doublon et ne réouvre pas un item terminé. Un item peut inclure un lien HTTP(S), une priorité numérique et une note locale. Les liens ne sont jamais ouverts par la CLI.
- `--json` est disponible sur toutes les commandes pour les scripts. Sur `add`, la sortie contient `id` et `created`. Sur `list` : un tableau, par défaut des items ouverts.
- Le stockage est local : `${XDG_STATE_HOME:-$HOME/.local/state}/bot-items/items.sqlite`. Pour une autre base, `--db chemin.sqlite` avant la commande. Les commandes ne sont pas un contrôle d’accès contre un autre processus du même utilisateur.

## Donner la CLI à un agent

`./botinuum --bot mon-bot context` produit le bloc à injecter dans les instructions de démarrage d’un agent. Le [guide agent](GUIDE-AGENT.md) explique l’intégration et donne les commandes JSON. Pour l’instant, Botinuum ne démarre pas d’agent lui-même.

## Rétention par bot

```bash
./botinuum --bot revue prune --days 30             # aperçu uniquement
./botinuum --bot revue prune --days 30 --json      # aperçu avec les identifiants
./botinuum --bot revue prune --days 30 --apply     # suppression définitive dans la base active
```

La durée est exprimée en jours de 24 h à partir du passage à `done`, pas de la création. Seuls les items terminés depuis au moins cette durée sont éligibles, dans la liste choisie. Rouvrir un item le protège ; le terminer à nouveau redémarre le délai. Les identifiants purgés ne sont pas réattribués. La CLI ne planifie aucune purge et ne modifie pas les sauvegardes.

## Si tu as utilisé le prototype

Aucun effacement ni changement de chemin de base à la mise à jour. Pour retrouver les anciennes données du bot par défaut, appelle `./botinuum --bot review-gitlab list --state all`. `brief` est conservé comme alias de `note`.

## Tests

`python3 -m unittest -v` couvre les commandes dans des bases temporaires, l’isolation par bot, la compatibilité avec les anciens items et les règles de rétention.
