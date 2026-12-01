# GitLab MR Watch

Plugin Orca qui lit tes merge requests GitLab avec `glab` et transmet les nouveautés à un bot Orca de
ton choix. Il ne modifie rien sur GitLab.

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
3. **Intervalle de scan** : 5 minutes par défaut, de 1 à 240. Un scan fait environ deux lectures par
   MR ; cinq minutes gardent une charge faible.

Dès que l'hôte est enregistré, le premier scan note l'existant sans rien envoyer. Les réglages du
plugin dans Orca montrent les mêmes valeurs.

- Un nouvel intervalle déplace tout de suite le prochain scan, compté depuis le dernier.
- Un nouvel hôte est lu au prochain scan. `glab` doit y être connecté. Chaque hôte garde son relevé
  et ses alertes en attente, qui ne repartent que lorsqu'on y revient.
- L'élément de la barre d'état donne l'heure du dernier scan ; un clic lance un scan.

## Ce qui est suivi

Les MR ouvertes dont tu es l'auteur (nouveaux commentaires des autres, pipeline de tête en échec) et
les MR ouvertes qui te demandent une review (nouvelle demande, ou demande répétée après ta review).
Une MR fermée ou fusionnée entre deux scans n'est plus lue.

Les nouveautés d'une MR partent dans un seul message : types et nombres de changements, identifiants
numériques, et lien vérifié pour l'instance configurée. Le bot traite ce message comme une demande
de son propriétaire, donc aucun titre, commentaire ou nom écrit dans GitLab n'y figure ; il les lit
lui-même avec les commandes `glab` en lecture seule que le message donne. Une lecture ou un envoi qui
échoue est signalé et repris au scan suivant. L'état est dans
`~/Library/Application Support/gitlab-mr-watch`, par hôte et par compte, lisible par toi seul ;
déplacer ce dossier refait un premier relevé.

## Tester

```sh
plugin/bin/gitlab-mr-watch scan --host <hôte> --dry-run   # n'envoie et n'enregistre rien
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
