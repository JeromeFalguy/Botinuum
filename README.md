# Botinuum

*Tes bots gardent le fil.*

Une petite CLI pour gérer une liste d’items persistante par bot. L’agent choisit quoi ajouter ; Botinuum stocke et affiche la liste. Pas de connexion GitLab, pas de framework, pas de compte, pas de lancement d’agent.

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

`botinuum --bot mon-bot context` produit le bloc à injecter dans les instructions de démarrage d’un agent. Le [guide agent](GUIDE-AGENT.md) explique l’intégration et donne les commandes JSON. Pour l’instant, Botinuum ne démarre pas d’agent lui-même.

## Rétention par bot

```bash
botinuum --bot revue prune --days 30             # aperçu uniquement
botinuum --bot revue prune --days 30 --json      # aperçu avec les identifiants
botinuum --bot revue prune --days 30 --apply     # suppression définitive dans la base active
```

La durée est exprimée en jours de 24 h à partir du passage à `done`, pas de la création. Seuls les items terminés depuis au moins cette durée sont éligibles, dans la liste choisie. Rouvrir un item le protège ; le terminer à nouveau redémarre le délai. Les identifiants purgés ne sont pas réattribués. La CLI ne planifie aucune purge et ne modifie pas les sauvegardes.

## Tests

`cargo test --locked` lance les tests d’intégration de la CLI : état, isolation par bot, persistance, rétention, contexte et écritures concurrentes.
