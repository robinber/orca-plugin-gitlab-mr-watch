# GitLab MR Watch

Plugin Orca qui lit tes merge requests GitLab avec `glab`, ainsi que les dépôts et MR que tu choisis de
suivre, et transmet à un bot Orca de ton choix ce qui demande ton attention. Il ne modifie rien sur
GitLab.

Le moteur est en Rust (`src/`) ; le worker et le panneau sont en TypeScript (`plugin/`). L'interface
et les messages sont en français.

## Prérequis

- macOS sur Apple silicon, seule plateforme vérifiée.
- L'application Orca 1.4.248 ou plus récente, avec sa commande `orca`.
- [`glab`](https://gitlab.com/gitlab-org/cli), connecté à ton instance, par exemple avec
  `glab auth login --hostname gitlab.example.com`.
- Rust 1.99 ou plus récent, pour compiler le moteur.

## Compiler

Le dépôt ne contient aucun binaire : le moteur se compile sur ta machine.

```sh
git clone https://github.com/robinber/orca-plugin-gitlab-mr-watch.git
cd orca-plugin-gitlab-mr-watch
./scripts/build-plugin.sh      # compile le moteur et le place dans plugin/bin/
orca plugin validate plugin    # vérifie le dossier sans rien charger
```

## Installer

Installe le dossier `plugin/` une fois le moteur compilé. Une installation depuis l'adresse du dépôt
n'aurait pas le moteur.

```sh
orca plugin install "$PWD/plugin"     # installe une copie
orca plugin dev load "$PWD/plugin"    # ou charge le dossier sur place
```

Le plugin exécute son propre code avec les droits de ton compte. Orca affiche les accès demandés et
une empreinte ; relance la commande avec `--approve <empreinte>`. L'empreinte change à chaque
reconstruction.

## Configurer

Dans le panneau GitLab MR Watch :

1. **Hôte GitLab** : vide au départ. Saisis le nom d'hôte auquel `glab` est connecté, sans
   `https://`, par exemple `gitlab.example.com`, puis « Enregistrer ». Aucun scan n'est lancé avant.
2. **Bot destinataire** : choisis-le dans le menu, rempli à l'ouverture. Sans bot utilisable, les
   alertes attendent et le panneau dit pourquoi.
3. **Intervalle de scan** : 5 minutes par défaut, de 1 à 240. Un scan fait quelques lectures de liste
   et quatre lectures par MR ouverte suivie ; cinq minutes gardent une charge faible.
4. **Périmètre suivi** (facultatif) : les dépôts et MR épinglées de cet hôte, et le réglage
   « Exclure les dépôts archivés », activé par défaut ; voir plus bas. Chaque changement est
   enregistré tout de suite et compte au scan suivant.

Dès que l'hôte est enregistré, le premier scan note l'existant sans rien envoyer. Les réglages du
plugin dans Orca montrent les mêmes valeurs.

- Un nouvel intervalle déplace tout de suite le prochain scan, compté depuis le dernier.
- Un nouvel hôte est lu au prochain scan. `glab` doit y être connecté. Chaque hôte garde son relevé
  et ses alertes en attente, qui ne repartent que lorsqu'on y revient.
- L'élément de la barre d'état donne l'heure du dernier scan ; un clic lance un scan.

## Périmètre

Sans dépôt nommé, le suivi couvre tes MR et les reviews qu'on te demande sur tout l'hôte, comme avant
la 0.5.0. Le panneau ajoute :

- **Des dépôts**, par leur chemin `groupe/projet` ou le lien d'une de leurs pages. Dès qu'un dépôt est
  nommé, tes MR et tes demandes de review ne sont suivies que dans les dépôts nommés. Une MR d'un
  autre qui t'y demande une review y est alors suivie en entier, tant que tu en es relecteur. L'option
  « Toutes les MR du dépôt » y suit aussi les MR des autres, éventuellement limitées à un label.
- **Des MR épinglées**, par leur lien ou `groupe/projet!12`, suivies où qu'elles soient, même hors des
  dépôts nommés et même si tu n'en es ni l'auteur ni relecteur.

Le périmètre est gardé par hôte. Une MR atteinte par plusieurs voies n'est lue et signalée qu'une fois.
Ce qu'une cible contient au moment où tu l'ajoutes est relevé sans alerte ; retirer une cible oublie ce
qu'elle seule apportait, et la rajouter refait ce relevé silencieux. Un chemin que GitLab ne connaît
pas est signalé à chaque scan et ne suit rien.

### Dépôts archivés

Le réglage « Exclure les dépôts archivés » est activé par défaut sur chaque hôte, y compris après une
mise à jour depuis la 0.5.0. Il est gardé par hôte, même sans dépôt ni épingle. Tant qu'il est
activé, une MR dont le dépôt est archivé n'est ni affichée, ni comptée, ni signalée, quelle que soit
la voie qui l'atteint : tes MR, tes reviews, un dépôt nommé, une épingle, une fusion ou sa dernière
lecture. Les alertes déjà en attente pour ce dépôt sont abandonnées, et un essai à blanc ne les
montre plus. Les dépôts actifs restent suivis comme avant.

Les dépôts nommés et les MR épinglées restent enregistrés. Quand un dépôt redevient visible, parce
qu'il est désarchivé ou que tu désactives le réglage, son historique est relevé sans alerte et ses
problèmes actuels réapparaissent sous « À traiter ». Une fois le réglage désactivé, les MR des dépôts
archivés sont suivies comme les autres. Les nouveautés des dépôts actifs, elles, continuent de partir
pendant ce changement : au premier scan qui inclut de nouveau les dépôts archivés, tes listes sont
relues une seconde fois sans eux, et seul ce qu'elles n'avaient pas montré est relevé sans alerte. Si
cette seconde lecture échoue, la liste concernée attend le scan suivant. De même, une fusion cachée
par l'archivage de son dépôt est relevée sans alerte quand ce dépôt redevient visible.

Les listes de tes MR, de tes reviews et de tes fusions demandent toujours explicitement à GitLab
d'inclure ou non les dépôts archivés (`non_archived`), car GitLab n'a pas la même valeur par défaut
selon la requête. Pour un dépôt que ces listes ne couvrent pas (dépôt nommé, épingle, MR sortie d'une
liste, alerte ou dernière lecture en attente), le scan lit `projects/:id` une fois par dépôt et par
scan, et seulement tant que le réglage est activé. Si cette lecture échoue ou ne dit pas si le dépôt
est archivé, rien n'est conclu : ses MR gardent leur dernier état connu, rien n'est signalé, les
alertes attendent et le scan suivant reprend.

## Ce qui est suivi

Une MR est suivie en entier quand elle est à toi, épinglée, dans un dépôt suivi pour « Toutes les MR »,
ou quand elle te demande une review dans un dépôt que tu as nommé. Pour chacune, tant qu'elle est
ouverte : nouveaux commentaires des autres, nouvelles approbations, nouvelle demande de changements
d'un relecteur, pipeline de tête en échec, conflit de fusion confirmé par GitLab, discussions qui
bloquent la fusion. S'y ajoutent :

- **La fusion** d'une de tes MR, quelle que soit la personne qui fusionne, toi compris, et celle d'une
  MR épinglée ou d'un dépôt suivi pour « Toutes les MR ». Commentaires, approbations et pipeline sont
  lus une dernière fois et partent dans le même message. Une MR fermée sans fusion ne donne pas
  d'alerte et sort du suivi.
- **Les reviews qu'on te demande** : nouvelle demande, ou demande répétée après ta review. Sans dépôt
  nommé, comme avant la 0.5.0, une MR qui te demande une review n'est lue que pour cela, pas pour ses
  commentaires ni ses problèmes. Quand tu n'en es plus relecteur, elle sort du suivi, sauf si une
  épingle ou un dépôt suivi en entier l'y garde ; si on te la redemande, son état est relevé sans
  alerte.

Une approbation compte dès qu'une personne l'a donnée dans GitLab, que les règles du projet soient
satisfaites ou non ; sur la MR d'un autre, la tienne n'est pas une nouveauté. Un problème qui dure ne
part qu'une fois : il repart s'il disparaît puis revient (pipeline relancé qui échoue de nouveau,
conflit résolu puis revenu, relecteur qui redemande des changements après une nouvelle review). Un
conflit ne compte que lorsque GitLab a vérifié la MR ; un état en cours de calcul ne résout rien. Les
discussions bloquantes viennent de `blocking_discussions_resolved` dans le détail de la MR, déjà lu,
complété par `detailed_merge_status` : elles ne comptent que dans un dépôt qui exige de résoudre les
discussions avant la fusion, et une réponse absente ou contradictoire ne résout rien. Le premier scan
d'un hôte est silencieux sur tout ce qui existe déjà.

Le panneau liste sous « À traiter » les MR qui attendent ta review ou ont un pipeline en échec, un
conflit, des discussions bloquantes ou des demandes de changements, même déjà signalées ou relevées
en silence. Tes MR et tes reviews passent en premier ; au-delà de 100, le panneau dit combien il en
laisse de côté. Une MR qu'un scan n'a pas pu relire, parce qu'une liste ou une lecture a échoué, reste
affichée avec ses derniers problèmes connus et la mention « dernier état connu ». Un scan qui échoue
entièrement garde la liste du dernier scan abouti, signalée comme telle. Une MR résolue, fermée,
fusionnée, sortie de sa liste ou dont la cible a été retirée disparaît au premier scan qui le constate.

Les nouveautés d'une MR partent dans un seul message : types et nombres de changements, identifiants
numériques, et lien vérifié pour l'instance configurée. Le bot traite ce message comme une demande
de son propriétaire, donc aucun titre, label, commentaire ou nom écrit dans GitLab n'y figure ; il les lit
lui-même avec les commandes `glab` en lecture seule que le message donne. Une lecture ou un envoi qui
échoue est signalé et repris au scan suivant. L'état est dans
`~/Library/Application Support/gitlab-mr-watch`, par hôte et par compte, lisible par toi seul ;
déplacer ce dossier refait un premier relevé.

### Ce qu'un scan périodique ne voit pas

- Une approbation donnée puis retirée entre deux scans. Si l'instance ne date pas les approbations,
  une approbation retirée puis redonnée entre deux scans ne se voit pas non plus.
- Ce qui arrive à une MR après sa fusion, ou entre le dernier scan et une fermeture sans fusion, sauf
  si elle rouvre.
- L'ordre exact des événements entre deux scans : le message les regroupe.
- La MR d'un autre, dans un dépôt suivi en entier, ouverte puis fusionnée ou fermée entre deux scans.
- La fusion d'une MR que tu relis seulement : elle sort de la liste de tes reviews sans message.
- Les discussions non résolues qui ne bloquent pas la fusion, le nombre de discussions et leurs
  auteurs : seul l'état bloquant de la MR est lu, sans requête de plus. Les demandes de changements
  viennent de l'état des relecteurs que donne GitLab ; une instance qui ne le fournit pas n'en
  signale aucune.
- Plus d'un label par dépôt : le filtre en prend un seul.
- Un dépôt archivé puis désarchivé avant qu'un scan n'ait jamais lu ses MR : ses demandes de review
  peuvent alors partir comme nouvelles, et une MR à toi plus récente que toutes celles déjà vues aussi.
- Une instance qui ignore `non_archived` : ses listes montrent alors les MR des dépôts archivés.
- Une demande de review arrivée dans un dépôt archivé pendant qu'il était caché : quand il redevient
  visible, elle est relevée sans alerte, comme son historique.
- Une fusion survenue dans un dépôt désarchivé entre son désarchivage et le scan suivant : elle est
  relevée sans alerte avec celles que l'archivage avait cachées. Une fusion dans un dépôt archivé
  sans qu'aucun scan l'ait vu archivé, puis désarchivé, part si elle est encore dans la fenêtre des
  fusions.
- Le premier scan qui inclut de nouveau les dépôts archivés lit chaque liste deux fois, à quelques
  instants d'écart : une MR d'un dépôt actif qui se ferme, fusionne ou ne te demande plus de review
  entre les deux lectures est relevée sans alerte, comme si elle avait été cachée.
- Après un changement du réglage, le panneau montre le dernier relevé jusqu'au scan suivant.

Les fusions de tes MR, elles, se rattrapent : après un arrêt ou une lecture en échec, toutes celles
survenues depuis sont signalées. Si la dernière lecture d'une MR fusionnée échoue, la fusion part
quand même et la lecture est retentée pendant 24 heures. Celle d'une MR épinglée part dès qu'une
lecture de l'épingle réussit. Celle d'une MR d'un autre dans un dépôt suivi en entier part si une
lecture la confirme dans les 24 heures qui suivent sa sortie de la liste ; au-delà, elle sort du suivi
sans message.

## Mettre à jour

La version 0.6.0 garde le format d'état 4 et ajoute le réglage « Exclure les dépôts archivés ». Un
périmètre enregistré par la 0.5.0, qui ne dit rien du réglage, l'active : les MR des dépôts archivés
disparaissent au premier scan, sans alerte, et leurs alertes en attente sont abandonnées. La 0.5.0 lit
encore cet état mais ne connaît pas le réglage : y revenir suit de nouveau les dépôts archivés et peut
signaler ce qui a changé dans leurs MR pendant qu'elles étaient cachées.

La version 0.5.0 convertit l'état de la 0.4.0 au format 4 à son premier scan. Les alertes en attente
sont gardées et partent avec leur formulation d'origine ; le suivi de tes MR continue sans nouveau
relevé. Les conflits, discussions bloquantes et demandes de changements déjà présents restent
silencieux. La 0.4.0 refuse de
lire le format 4, sans le modifier : pour y revenir, déplace le dossier d'état.

La version 0.4.0 convertit l'état de la 0.3.0 au format 3 à son premier scan. Les alertes en attente
sont gardées ; les approbations et fusions antérieures restent silencieuses. La 0.3.0 refuse de lire le
format 3, sans le modifier : pour y revenir, déplace le dossier d'état, ce qui refait un premier relevé
et laisse de côté les alertes en attente.

## Tester

```sh
plugin/bin/gitlab-mr-watch scan --host <hôte> --dry-run   # n'envoie et n'enregistre rien
plugin/bin/gitlab-mr-watch scan --host <hôte> --dry-run \
  --scope='{"projects":[{"path":"groupe/projet","everyone":true}],"pins":["groupe/autre!12"]}'
plugin/bin/gitlab-mr-watch scan --host <hôte> --dry-run \
  --scope='{"excludeArchived":false}'                # inclut les dépôts archivés
plugin/bin/gitlab-mr-watch bots

cargo test --locked
orca plugin test plugin && orca plugin check plugin
./scripts/typecheck-plugin.sh                       # télécharge TypeScript avec npm
node scripts/check-plugin-host.mjs                  # vrai hôte de worker d'Orca, GitLab et bot simulés
node scripts/check-plugin-host.mjs --real <hôte>    # vrais glab et orca, lecture seule
```

Codes de sortie de `scan` : 0 complet, 1 échec, 2 arguments refusés, 3 incomplet (lecture manquée
ou alerte en attente), 4 un autre scan est en cours.

## Licence

Le code de ce dépôt est sous licence [BSD Zero Clause](LICENSE) (`0BSD`). Les crates nommées dans
`Cargo.lock` ne sont pas copiées ici et gardent leurs propres licences : toutes proposent MIT, et
`unicode-ident` ajoute Unicode-3.0. Si tu redistribues un moteur compilé, joins les notices des
crates qu'il contient ; `cargo deny list` énumère leurs licences.
