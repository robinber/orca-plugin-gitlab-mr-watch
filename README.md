# GitLab MR Watch

GitLab MR Watch is a read-only Orca plugin for GitLab. It notifies the Orca bot you choose when
someone requests your review or when there's new activity on a merge request (MR) you follow.
The panel and alerts are in French.

## Install

- macOS on Apple silicon (the only tested platform)
- Orca 1.4.248 or later with the `orca` command
- Rust 1.99 or later
- [`glab`](https://gitlab.com/gitlab-org/cli), signed in to your GitLab host
  (for example, `glab auth login --hostname gitlab.example.com`)

Build the engine locally, then install from the `plugin/` folder.

```sh
git clone https://github.com/robinber/orca-plugin-gitlab-mr-watch.git
cd orca-plugin-gitlab-mr-watch
./scripts/build-plugin.sh
orca plugin validate plugin
orca plugin install "$PWD/plugin"
```

The plugin runs with your account's permissions. Review the access Orca lists, then run the
approval command it displays (`--approve <fingerprint>`).

## Set up the first scan

Open **GitLab MR Watch** in Orca.

1. Choose a bot under **Bot destinataire**. Alerts wait if the bot is unavailable.
2. In **Hôte GitLab**, enter your `glab` hostname without `https://`, such as `gitlab.example.com`.
3. Set **Intervalle de scan (minutes)** to a value from 1 to 240 minutes (default 5), then click
   **Enregistrer**.

The first scan records existing activity without sending alerts. **À traiter** lists MRs awaiting
your review or with unresolved problems. Use **Scanner maintenant** to scan now, or **Scan à blanc**
to preview alerts without sending or saving anything.

## Choose what to watch

By default, the plugin watches activity on your own MRs across the host. For other people's MRs,
it alerts you to new or repeat requests for your review. Use **Périmètre suivi** to change what
you watch on this host.

- **Projects.** Add a project by URL or path (`group/project`) to limit your MRs and review requests
  to the listed projects. In those projects, you also get activity alerts for MRs you're asked to
  review. To watch everyone's MRs, enable **Toutes les MR du dépôt, pas seulement les tiennes**.
  You can filter by one label.
- **Pinned MRs.** Add an MR by URL or reference (`group/project!12`) to follow it even outside
  the listed projects.
- **Archived projects.** **Exclure les dépôts archivés** is on by default. It hides archived
  projects' MRs, including pins, and drops their pending alerts.

Changes apply on the next scan. Newly added projects and pins start without alerts for past activity.

## Alerts and limits

Activity alerts cover comments from others, new approvals, change requests, failures in the MR's
latest pipeline, confirmed merge conflicts, and discussions that block merging. Each scan groups
changes into one message per MR, with read-only `glab` commands the bot can use to look up details.

- A problem triggers an alert when it appears and again if it clears and returns. If a scan
  cannot refresh an MR, the panel shows its last known state.
- The bot receives merge alerts for your MRs, pinned MRs, and MRs in projects where you follow
  everyone's work. An MR you only review leaves your review list silently when merged.
- Polling can miss an approval withdrawn between scans or someone else's MR opened and closed
  between scans. After downtime, the plugin catches up on merges of your own MRs.

<details>
<summary>Preview alerts from the command line</summary>

To preview the default scope, replace `gitlab.example.com` with your host.

```sh
plugin/bin/gitlab-mr-watch scan --host gitlab.example.com --dry-run
```

Exit codes are 0 for a complete scan, 1 for failure, 2 for invalid arguments, 3 for a partial
scan (a failed read or a pending alert), and 4 if another scan is running.

</details>

## Upgrading to 0.7.0

History and pending alerts carry over from 0.5.0 and 0.6.0. For older versions, move only the
`state.json` file named in the error. The next scan starts fresh for that account. Old pending
alerts remain in the moved file.

## License

[BSD Zero Clause](LICENSE) (`0BSD`). When redistributing the compiled engine, include the license
notices for the bundled crates. `cargo deny list` lists their licenses.
