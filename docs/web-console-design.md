# Premier jet de la console Botinuum

Le design a été élaboré avec **UI UX Pro Max**, dépôt public `nextlevelbuilder/ui-ux-pro-max-skill`, commit `c5bf3c9af7498dd38ffc0cf74b3c244208d42ea6`. Le code Python du moteur de recherche et les accès aux fichiers ont été contrôlés avant l'exécution locale ; pas d'installation globale ou de dépendance de production.

Commande exécutée depuis le dépôt de la recherche :

```sh
python3 src/ui-ux-pro-max/scripts/search.py 'dark developer agent operations dashboard' --design-system -p 'Botinuum' --density 8 --variance 3 --format markdown
```

La recommandation obtenue : app shell (sidebar, recherche, grille/tables et détail), minimalisme suisse, surfaces ardoise foncée à fort contraste, bordures fines, statuts sémantiques, typographie technique et interactions brèves. L'adaptation au projet utilise une couleur d'action indigo claire, vert réservé au succès, ambre pour les décisions, couleurs jamais seules pour exprimer une information importante. Les polices sont celles du système, sans requête Google Fonts, les icônes SVG sont locales et la console ne charge aucune ressource distante. Pas de framework frontend : HTML, CSS et JavaScript directement embarqués.

La navigation principale donne accès aux bots/groupes rangés par dossiers et favoris, à la recherche et aux décisions. Le contenu privilégie les conversations persistantes et les résultats enregistrés, avec le fil sélectionné et les tâches à côté. Sur mobile le volet latéral devient un menu et les détails passent sous la conversation. Les actions délicates affichent un aperçu lié à sa révision ; les permissions interactives du moteur restent dans le terminal natif. Des états de chargement, erreur, vide, focus et réduction du mouvement sont prévus.
