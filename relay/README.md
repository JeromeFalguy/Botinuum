# Relais webhooks GitHub / GitLab

`GitHub ou GitLab → endpoint HTTPS → relais local → file SQLite → botinuum bot wake`

Le cœur Botinuum reste sans serveur HTTP. Le relais est un **binaire Rust
optionnel**, `botinuum-relay`, dans le même workspace Cargo. Il fonctionne
sous Linux et WSL, sans Python ni serveur SQLite externe. Il n’a pas besoin
de jeton API. Il prend en charge les PR GitHub (y compris Enterprise Server)
et les MR GitLab (SaaS ou Self-Managed), ainsi que les issues des deux
fournisseurs. Les push isolés et commentaires ne sont pas pris en charge.

Depuis le dépôt :

```bash
cargo install --path . --locked             # botinuum, si nécessaire
cargo install --path crates/relay --locked  # botinuum-relay
```

Le relais évolue indépendamment du cœur tant qu’il respecte la commande
`botinuum bot wake --event-id … --event-data … --json` disponible dans
Botinuum **0.5.0+**. Les deux packages ont leur propre version.

## Préparer le bot et la route

1. Installer Botinuum 0.5.0+ (`cargo install --path . --locked` dans le dépôt),
   puis créer et authentifier un bot Claude ou Codex en profil dédié comme
   décrit dans le [README principal](../README.md). Au démarrage, `serve`
   et `worker` signalent sur stderr les routes vers des bots en profil
   partagé, qui chargent les réglages et outils de l’utilisateur.
   Ajouter un déclencheur du type `event`
   dans son `bot.json`. Exemple :

   ```json
   {
     "id": "revue-github",
     "agent": "codex",
     "profile": "dedicated",
     "triggers": {
       "pr": {
         "type": "event",
         "prompt": "Prépare une relecture de cette PR et note les points dans ma todo. Ne publie rien."
       }
     }
   }
   ```

2. Copier [config.example.json](config.example.json) hors des dossiers des bots.
   Ne garder que les routes utiles. Remplacer les chemins absolus, le dépôt
   et le nom du déclencheur. `instance` est l’URL web publique du fournisseur
   (schéma, hôte, port si nécessaire, et éventuel préfixe d’installation).
   Par exemple `https://git.entreprise.net:8443/gitlab` ou
   `https://github.entreprise.net`. Ce n’est ni l’URL API ni celle du relais.
   Le relais n’utilise jamais un hôte ou un chemin fourni par la requête pour
   joindre un service ou sélectionner un bot.
3. Définir un secret **distinct** par route dans l’environnement du processus
   `serve`. Ne pas mettre les secrets dans le dépôt, le dossier du bot ou
   dans la ligne de commande. Pour GitHub, configurer le même secret dans le
   webhook et choisir `application/json` / **Pull requests**.
   Pour GitLab choisir **Merge request events** et le secret dans **Secret
   token** (`gitlab-token`, compatible avec les versions plus anciennes).
   Si l’instance propose **Signing token**, préférer `gitlab-signing` et
   la clé `whsec_…`. Ce mode n’accepte pas le token historique à la place
   d’une signature. Garder la vérification TLS activée.

| Fournisseur | Actions de route disponibles |
| --- | --- |
| GitHub | `opened`, `reopened`, `ready_for_review`, `review_requested`, `synchronize`, `closed` |
| GitLab | `open`, `reopen`, `update`, `close`, `merge`, `approval`, `unapproval`, `approved`, `unapproved` |

Option `reviewerId` : ID numérique de l’utilisateur **sur l’instance
concernée**. Sur GitHub, utiliser `["review_requested"]` pour filtrer les
demandes individuelles. Sur GitLab, utiliser `["open","update"]` pour filtrer
les MR qui incluent déjà ce relecteur à l’ouverture ou celles où il vient
d’être ajouté. Un push ou une modification qui ne change pas cette attribution
ne réveille pas le bot avec ce filtre. Les demandes d’équipe ne sont pas
filtrées comme des demandes individuelles.

## Issues : par dépôt ou par assignation

Le relais **0.2.0+** accepte les routes `"kind": "issue"`. Sans champ
`kind`, une route continue de traiter les PR/MR. Configure le webhook du
dépôt avec **Issues** sur GitHub ou **Work item events** (ou **Issues events**
selon la version) sur GitLab. Il faut configurer une URL de webhook par route,
avec son propre secret. Les fournisseurs **envoient** les événements : aucun
polling de leur API. Le worker ne surveille que la file locale SQLite.

| Route `kind: issue` | GitHub | GitLab |
| --- | --- | --- |
| Toutes les issues du dépôt, à l’ouverture ou à la réouverture | `actions: ["opened","reopened"]` | `actions: ["open","reopen"]` |
| Seulement les issues nouvellement assignées à un utilisateur | `actions: ["assigned","opened"]` + `assigneeId` | `actions: ["open","update"]` + `assigneeId` |

`assigneeId` est l’ID numérique de l’utilisateur **sur l’instance de la
route**. Avec le filtre, une issue créée déjà assignée peut déclencher le
bot. Sur GitLab, une simple édition d’une issue qui était déjà assignée ne
suffit pas : le webhook doit indiquer que l’utilisateur vient d’être ajouté.
Pour une route non filtrée, les autres actions possibles sont `closed`,
`edited`, `assigned`, `unassigned`, `labeled`, `unlabeled` sur GitHub
et `update`, `close` sur GitLab.

Voir [les quatre routes d’exemple](issues.example.json). Sur un même dépôt,
une assignation peut légitimement réveiller deux bots si leurs deux routes
correspondent. Il n’y a pas de reprise automatique des anciennes issues.
Les issues confidentielles GitLab et les autres types de work items sont
ignorés. Le bot reçoit `kind: "issue"`, le numéro, l’URL, l’action, le dépôt
et le fournisseur. Les titres, descriptions et commentaires ne transitent
pas par le relais.

Pour un dépôt qui accepte des issues externes, commence par un bot de triage.
Si tu veux lui donner la main sur des correctifs, limite-le à une branche
ou un worktree dédié et garde une validation humaine avant fusion. Les droits
de lecture et d’écriture du bot restent indépendants du secret webhook.

## Lancer le relais

Dans deux processus, avec le même fichier JSON. Le worker tourne avec le
compte Linux qui possède les bots et la session authentifiée Codex/Claude.
Il n’a pas besoin des secrets webhook. Pour la todo déjà configurée dans
un autre chemin, indiquer `botDb` dans la route.

```bash
botinuum-relay --config "$HOME/botinuum-relay.json" serve --port 8484
botinuum-relay --config "$HOME/botinuum-relay.json" worker --watch
```

Le serveur n’écoute que sur **127.0.0.1**. Créer sur un proxy HTTPS existant
une route qui transfère les POST et leurs en-têtes sans réécrire le corps :
`https://adresse-du-relais/hooks/<nom-de-route>` vers
`http://127.0.0.1:8484/hooks/<nom-de-route>`. Fixer une limite de corps
et un débit raisonnables au proxy, laisser le buffering des requêtes activé.
Ne pas exposer directement le serveur HTTP du relais. Si GitLab/GitHub auto-hébergé
peut joindre le proxy sur le LAN/VPN, aucun port public n’est nécessaire.
Pour GitHub.com le proxy doit être joignable par GitHub ; les routes privées
du LAN ne le sont pas. Aucune exposition ni installation n’est automatique.

La réception répond vite : `202 queued` après écriture du résumé dans la
file. `200 ignored` signifie que l’événement ne correspond pas à la route
(y compris un ping GitHub) ; `200 duplicate` qu’il a déjà été mis en file.
Le worker fait jusqu’à cinq tentatives espacées pour les échecs réels et
rapporte son état sans journaliser les payloads d’origine. Un bot occupé
ou mis en pause renvoie `busy` ou `paused` : le relais conserve l'événement
en attente, le réessaie après 30 s sans consommer de tentative, et traite
les autres événements éligibles. Mets à jour les deux binaires pour cette
compatibilité. Un statut `done` indique que Botinuum a accepté le réveil ;
un pré-check peut l’avoir ignoré volontairement. En cas de crash, Botinuum
déduplique le réveil par ID ; un résultat de tour inconnu demande une
relance explicite du propriétaire. Ce n’est pas une garantie « exactement
une fois » si le modèle a agi avant un crash. La file est locale, plafonnée
à 1 000 réveils en attente. Un worker par fichier SQLite ; pas de purge
automatique des entrées ou des échecs.

```bash
botinuum-relay --config "$HOME/botinuum-relay.json" status
botinuum bot history --dir "$HOME/bots/revue-github" --json
```

Le bot ne reçoit que fournisseur, dépôt, action, numéro et URL validée.
Le titre, les commentaires et la description restent hors du prompt. Un
fichier de consignes ne limite pas les permissions : privilégier un bot
isolé et des accès en lecture seule. Garder le relais, ses secrets et sa
file hors des dossiers modifiables par les bots.

## Passer du relais Python au relais Rust

Si tu avais déjà essayé le relais Python, arrête ses deux processus avant
de démarrer leurs équivalents Rust. **Le JSON de configuration, les routes,
les secrets, la file SQLite et les IDs de déduplication restent compatibles** ;
garde les mêmes chemins et noms de routes. Aucun changement de webhook
n’est nécessaire si le proxy garde la même adresse.

## Vérification

```bash
cargo test --workspace --locked
cargo build --workspace --locked
BOTINUUM_RELAY_E2E_CORE="$PWD/target/debug/botinuum" cargo test -p botinuum-relay --locked
```

Les tests Rust démarrent le relais sur un port local : signature GitHub,
GitLab signé et token ancien, rejet des requêtes invalides, filtre relecteur,
déduplication et reprise de la file après arrêt. Les fixtures d’issues
couvrent le dépôt entier, les assignations et l’absence de réveil sur une
édition sans nouvelle assignation. Le test avec
`BOTINUUM_RELAY_E2E_CORE` appelle le vrai binaire Botinuum et vérifie que les
événements reprennent la même session avec un faux Claude, sans facturation.
Une première livraison réelle de chaque instance reste à vérifier après
déploiement.

Docs : [GitHub](https://docs.github.com/en/webhooks/using-webhooks/validating-webhook-deliveries)
· [GitLab](https://docs.gitlab.com/user/project/integrations/webhooks/)
· [événements GitHub](https://docs.github.com/en/webhooks/webhook-events-and-payloads#issues)
· [événements GitLab](https://docs.gitlab.com/user/project/integrations/webhook_events/#work-item-events).
