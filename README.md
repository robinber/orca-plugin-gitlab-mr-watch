# GitLab MR Watch

Plugin Orca qui lit tes merge requests GitLab avec `glab` et transmet les nouveautés à un bot Orca de
ton choix : nouveaux commentaires, demandes de review et pipelines en échec. Il ne modifie rien sur
GitLab.

Le code arrive avec la première version. Elle se compile sur ta machine avec Rust, s'installe depuis
le dossier `plugin/`, et ne lit rien tant que tu n'as pas indiqué ton hôte GitLab, par exemple
`gitlab.example.com`.
