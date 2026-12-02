// Runs the built plugin in the worker host of the installed Orca, without loading it into Orca.
//
// The worker is forked as Orca 1.4.279 forks it: same entry point, Electron as Node, reduced
// environment, IPC protocol and kill delay. This script answers its host calls.
//   node scripts/check-plugin-host.mjs                  simulated GitLab and bots, temporary state
//   node scripts/check-plugin-host.mjs --real <host>    real glab and orca, read-only: bot list, dry run
import assert from 'node:assert/strict'
import { execFileSync, fork, spawnSync } from 'node:child_process'
import { chmodSync, cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ORCA = process.env.ORCA_APP ?? '/Applications/Orca.app'
const ELECTRON = join(ORCA, 'Contents/MacOS/Orca')
const HOST_ENTRY = join(ORCA, 'Contents/Resources/app.asar.unpacked/out/main/plugin-host-entry.js')
const PLUGIN = join(dirname(fileURLToPath(import.meta.url)), '../plugin')
const KEPT = ['HOME', 'USER', 'LOGNAME', 'LANG', 'LC_ALL', 'LC_CTYPE', 'TZ', 'TMPDIR', 'SSH_AUTH_SOCK']
const ORCA_STOP_MS = 2_000

/** The environment Orca gives a worker, with the PATH of an app started from the Finder. */
function workerEnvironment() {
  const kept = KEPT.flatMap((name) => (process.env[name] ? [[name, process.env[name]]] : []))
  return {
    ...Object.fromEntries(kept),
    PATH: '/usr/bin:/bin:/usr/sbin:/sbin',
    GIT_TERMINAL_PROMPT: '0',
    ELECTRON_RUN_AS_NODE: '1'
  }
}

async function startWorker(pluginRoot, data) {
  const manifest = JSON.parse(readFileSync(join(pluginRoot, 'orca-plugin.json'), 'utf8'))
  const child = fork(HOST_ENTRY, [], {
    execPath: ELECTRON,
    execArgv: [],
    env: workerEnvironment(),
    cwd: '/',
    serialization: 'advanced',
    stdio: ['ignore', 'inherit', 'inherit', 'ipc']
  })
  const worker = { child, views: [], statusBar: [], logs: [], ready: null }
  const waiting = new Map()
  let nextId = 0
  /** Orca tells the worker of every change, its own included, before it answers. */
  const changeSetting = (key, value) => {
    data.settings[key] = value
    const payload = { area: 'settings', key }
    child.send({ orca: 1, kind: 'evt', event: 'data.changed', payload })
  }
  const answers = {
    'settings.get': () => ({ settings: data.settings }),
    'settings.set': ({ key, value }) => {
      changeSetting(key, value)
      return { ok: true }
    },
    'storage.get': ({ key }) => ({ value: data.storage[key] ?? null }),
    'storage.set': ({ key, value }) => {
      data.storage[key] = value
      return { ok: true }
    },
    'statusBar.update': (item) => {
      worker.statusBar.push(item)
      return { ok: true }
    }
  }
  const ready = new Promise((resolve, reject) => {
    child.on('exit', (code) => reject(new Error(`worker exited before ready (${code})`)))
    child.on('message', (message) => {
      if (message.kind === 'req') {
        const answer = answers[message.method]
        assert.ok(answer, `unexpected host call ${message.method}`)
        child.send({ orca: 1, kind: 'res', id: message.id, result: answer(message.params) })
      } else if (message.kind === 'res') {
        const { resolve: done, reject: fail } = waiting.get(message.id)
        waiting.delete(message.id)
        if (message.error) {
          fail(new Error(message.error.message))
        } else {
          done(message.result)
        }
      } else if (message.event === 'ready') {
        resolve(message.payload.commands)
      } else if (message.event === 'fatal') {
        reject(new Error(message.payload.error))
      } else if (message.event === 'log') {
        worker.logs.push(message.payload.message)
      } else if (message.event === 'panel.post') {
        worker.views.push(message.payload.payload)
      }
    })
  })
  const request = (method, params) =>
    new Promise((resolve, reject) => {
      nextId += 1
      waiting.set(nextId, { resolve, reject })
      child.send({ orca: 1, kind: 'req', id: nextId, method, params })
    })
  worker.changeSetting = changeSetting
  worker.panel = (name, input) =>
    request('panel.request', {
      name,
      input,
      panel: { id: 'p1', surface: 'panel', contributionId: 'watch' }
    })
  worker.command = (commandId) => request('command.invoke', { commandId })
  worker.stop = async () => {
    const began = Date.now()
    const exited = new Promise((resolve) => child.once('exit', resolve))
    child.send({ orca: 1, kind: 'evt', event: 'shutdown' })
    const code = await exited
    return { code, elapsed: Date.now() - began }
  }
  child.send({
    orca: 1,
    kind: 'evt',
    event: 'init',
    payload: {
      pluginId: `local.${manifest.id}`,
      pluginRoot,
      mainEntry: manifest.main,
      grantedCapabilities: manifest.capabilities.map((capability) => capability.kind)
    }
  })
  worker.commands = await ready
  return worker
}

async function until(what, condition, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const value = await condition()
    if (value) {
      return value
    }
    assert.ok(Date.now() < deadline, `timed out: ${what}`)
    await new Promise((resolve) => setTimeout(resolve, 25))
  }
}

function defaultSettings() {
  const manifest = JSON.parse(readFileSync(join(PLUGIN, 'orca-plugin.json'), 'utf8'))
  return Object.fromEntries(manifest.contributes.settings.map(({ key, default: value }) => [key, value]))
}

const passed = (what) => console.log(`ok  ${what}`)

/** Real glab and orca, in read-only operations that record nothing. */
async function checkRealTools(host) {
  assert.ok(host, 'name the GitLab host: --real <host>')
  const state = join(homedir(), 'Library/Application Support/gitlab-mr-watch')
  const hadState = existsSync(state)
  // A scan that just ended keeps the periodic one away.
  const settings = { ...defaultSettings(), gitlabHost: host }
  const lastScan = {
    status: 'ok',
    dryRun: false,
    host,
    finishedAt: Date.now(),
    user: null,
    baseline: false,
    authored: 0,
    reviews: 0,
    followed: 0,
    alerts: [],
    attention: [],
    attentionTotal: 0,
    pending: 0,
    recipient: { state: 'notSelected' },
    errors: []
  }
  const worker = await startWorker(PLUGIN, { settings, storage: { lastScan: [lastScan] } })
  try {
    const { bots } = await worker.panel('bots.list')
    assert.ok(bots.every((bot) => typeof bot.id === 'string' && typeof bot.name === 'string'))
    passed(`bots.list through the app's own orca: ${bots.length} bots`)
    await worker.panel('watch.scan', { mode: 'dryRun' })
    const view = await until('dry run', () => worker.views.find((each) => each.lastDryRun), 300_000)
    const { status, authored, reviews, baseline, errors } = view.lastDryRun
    console.log({ status, authored, reviews, baseline, errors })
    assert.notEqual(status, 'failed')
    passed('dry run through the real glab')
    assert.equal(existsSync(state), hadState)
    passed('no state was created')
  } finally {
    await worker.stop()
  }
}

const GLAB = `#!/bin/sh
here=$(dirname "$0")
for endpoint in "$@"; do :; done
echo $$ >> "$here/glab.pids"
echo "$*" >> "$here/glab.log"
[ -f "$here/hang" ] && exec sleep 120
[ -f "$here/down" ] && { echo 'HTTP 500' >&2; exit 1; }
# A listing across projects without archived ones leaves out g/p (3) once it is archived.
case "$endpoint" in
  merge_requests*non_archived=true*sort=desc) [ -f "$here/archived-3" ] && { echo '[]'; exit 0; } ;;
  merge_requests*non_archived=true*) [ -f "$here/archived-3" ] && exit 0 ;;
esac
case "$endpoint" in
  user) echo '{"id":1,"username":"moi"}' ;;
  projects/3|projects/7|projects/9)
    archived=false; [ -f "$here/archived-\${endpoint#projects/}" ] && archived=true
    printf '{"id":%s,"name":"MARQUEUR","archived":%s}\n' "\${endpoint#projects/}" "$archived" ;;
  merge_requests*state=merged*sort=desc) echo '[]' ;;
  merge_requests*state=merged*) cat "$here/merged.ndjson" ;;
  merge_requests*author_id=1*) cat "$here/mr.json" ;;
  merge_requests*) ;;
  projects/g%2Fsub%2Fp) echo '{"id":7}' ;;
  projects/7/merge_requests?state=opened*) cat "$here/followed.json" ;;
  projects/7/merge_requests/30/notes*) cat "$here/followed-notes.ndjson" ;;
  projects/autre%2Fdepot/merge_requests/40) cat "$here/pinned.json" ;;
  */notes*) cat "$here/notes.ndjson" ;;
  */approvals) cat "$here/approvals.json" ;;
  */reviewers*) ;;
  *) echo '{"head_pipeline":null}' ;;
esac
`
const MR = {
  id: 10,
  iid: 10,
  project_id: 3,
  title: 'MARQUEUR-TITRE',
  web_url: 'https://gitlab.example/g/p/-/merge_requests/10',
  author: { id: 1, username: 'moi' },
  references: { full: 'g/p!10' }
}
/** Someone else's, in project `g/sub/p` (7), followed with all its merge requests. */
const FOLLOWED_MR = {
  ...MR,
  id: 30,
  iid: 30,
  project_id: 7,
  web_url: 'https://gitlab.example/g/sub/p/-/merge_requests/30',
  author: { id: 5, username: 'marqueur-autre' },
  labels: ['MARQUEUR-LABEL']
}
/** Someone else's, pinned in `autre/depot` (9), which GitLab found in conflict. */
const PINNED_MR = {
  ...FOLLOWED_MR,
  id: 40,
  iid: 40,
  project_id: 9,
  web_url: 'https://gitlab.example/autre/depot/-/merge_requests/40',
  state: 'opened',
  head_pipeline: null,
  merge_status: 'cannot_be_merged',
  has_conflicts: true,
  blocking_discussions_resolved: true
}
const FAKE_ORCA = `#!/bin/sh
here=$(dirname "$0")
case "$1" in
  bot) echo '{"ok":true,"result":{"bots":[{"id":"bot-simule","name":"Simulé","paused":false}]}}' ;;
  *) printf '%s\\n' "$@" >> "$here/sent.log"; cat >> "$here/sent.log"
     echo '{"ok":true,"result":{"messageId":"msg_simule"}}' ;;
esac
`
/** Points the engine at the stand-ins instead of the tools the worker found. */
const engineWrapper = (engine, folder) => `#!/bin/sh
for arg; do shift; case "$arg" in --orca=*) ;; *) set -- "$@" "$arg" ;; esac; done
if [ "$1" = scan ]; then set -- "$@" --glab='${folder}/glab' --state-dir='${folder}/state'; fi
echo $$ >> '${folder}/engine.pids'
exec '${engine}' "$@" --orca='${folder}/orca'
`

function simulation() {
  const folder = mkdtempSync(join(tmpdir(), 'mr-watch-host-'))
  const write = (name, text, mode = 0o644) => {
    writeFileSync(join(folder, name), text)
    chmodSync(join(folder, name), mode)
  }
  cpSync(PLUGIN, join(folder, 'plugin'), { recursive: true })
  write('glab', GLAB, 0o755)
  write('orca', FAKE_ORCA, 0o755)
  write('plugin/bin/gitlab-mr-watch', engineWrapper(join(PLUGIN, 'bin/gitlab-mr-watch'), folder), 0o644)
  write('notes.ndjson', '')
  write('merged.ndjson', '')
  write('approvals.json', JSON.stringify({ approved: true, approved_by: [] }))
  write('mr.json', JSON.stringify(MR))
  write('followed.json', JSON.stringify(FOLLOWED_MR))
  write('followed-notes.ndjson', '')
  write('pinned.json', JSON.stringify(PINNED_MR))
  const pids = (name) =>
    existsSync(join(folder, name))
      ? readFileSync(join(folder, name), 'utf8').trim().split('\n').map(Number)
      : []
  return { folder, write, pids, root: join(folder, 'plugin') }
}

function isRunning(pid) {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

async function checkSimulated() {
  const sim = simulation()
  const data = {
    settings: { ...defaultSettings(), gitlabHost: 'gitlab.example', botId: 'bot-simule' },
    storage: {}
  }
  try {
    let worker = await startWorker(sim.root, data)
    assert.deepEqual(worker.commands.sort(), ['dry-run', 'scan-now'])
    passed('the worker activates and registers its commands')
    assert.equal(worker.statusBar.at(-1).text, 'MR')

    const first = await until('first periodic scan', () => worker.views.find((each) => each.lastScan))
    assert.equal(first.lastScan.status, 'ok', first.lastScan.errors.join())
    assert.equal(first.lastScan.baseline, true)
    assert.equal(existsSync(join(sim.folder, 'sent.log')), false)
    await until('the status bar', () => /^MR \d\d:\d\d$/.test(worker.statusBar.at(-1).text))
    passed('the first scan runs by itself, silently, and dates the status bar item')

    sim.write(
      'notes.ndjson',
      JSON.stringify({
        id: 100,
        system: false,
        body: 'MARQUEUR-NOTE',
        author: { id: 2, username: 'marqueur-auteur' }
      })
    )
    assert.match(await worker.command('dry-run'), /1 alerte à envoyer/)
    assert.equal(existsSync(join(sim.folder, 'sent.log')), false)
    passed('a dry run sends nothing')

    assert.match(await worker.command('scan-now'), /1 alerte envoyée/)
    const sent = readFileSync(join(sim.folder, 'sent.log'), 'utf8')
    for (const line of ['--from\ngitlab-mr-watch\n', '--to\nbot:bot-simule\n', '--type\nhandoff\n']) {
      assert.ok(sent.includes(line), sent)
    }
    assert.ok(sent.includes('--subject\nGitLab projet 3 MR !10 : 1 nouveau commentaire\n'), sent)
    assert.ok(sent.includes('Lien : https://gitlab.example/g/p/-/merge_requests/10\n'), sent)
    assert.doesNotMatch(sent, /marqueur/i)
    assert.match(await worker.command('scan-now'), /0 alerte envoyée/)
    passed('the status bar command hands the news to the selected bot, once, without GitLab text')

    sim.write('hang', '')
    await worker.panel('watch.scan', { mode: 'live' })
    const known = sim.pids('glab.pids').length
    await until('a hanging glab', () => sim.pids('glab.pids').length >= known && isRunning(sim.pids('glab.pids').at(-1)))
    const stopped = await worker.stop()
    assert.equal(stopped.code, 0)
    assert.ok(stopped.elapsed < ORCA_STOP_MS, `${stopped.elapsed} ms`)
    assert.ok([...sim.pids('engine.pids'), ...sim.pids('glab.pids')].every((pid) => !isRunning(pid)))
    passed(`disabling during a scan ends the worker, engine and glab (${stopped.elapsed} ms)`)

    worker = await startWorker(sim.root, data)
    await worker.panel('watch.scan', { mode: 'live' })
    const before = sim.pids('glab.pids').length
    await until('a hanging glab', () => sim.pids('glab.pids').length > before - 1 && isRunning(sim.pids('glab.pids').at(-1)))
    worker.child.kill('SIGKILL')
    await until(
      'the engine of a killed worker to stop',
      () => [...sim.pids('engine.pids'), ...sim.pids('glab.pids')].every((pid) => !isRunning(pid)),
      5_000
    )
    passed('a killed worker leaves no engine or glab behind')
  } finally {
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

/** The settings the manifest gives, then what a person does first. */
async function checkNewInstallation() {
  const sim = simulation()
  const data = { settings: defaultSettings(), storage: {} }
  let worker
  try {
    worker = await startWorker(sim.root, data)
    const { bots } = await worker.panel('bots.list')
    assert.deepEqual(bots, [{ id: 'bot-simule', name: 'Simulé', paused: false }])
    worker.changeSetting('botId', bots[0].id)
    await until('the bot', () => worker.views.at(-1).botId === 'bot-simule')
    for (const id of worker.commands) {
      assert.match(await worker.command(id), /indique d'abord l'hôte GitLab/)
    }
    const { host, running, nextScanAt } = await worker.panel('watch.scan', { mode: 'live' })
    assert.deepEqual({ host, running, nextScanAt }, { host: '', running: null, nextScanAt: null })
    await assert.rejects(worker.panel('settings.save', { host: '' }), /Indique un nom/)
    // Longer than the delay before a first scan.
    await new Promise((resolve) => setTimeout(resolve, 3_000))
    assert.deepEqual(sim.pids('glab.pids'), [])
    assert.equal(existsSync(join(sim.folder, 'state')), false)
    passed('a new installation lists the bots, and reads no GitLab before a host is named')

    await worker.panel('settings.save', { host: 'gitlab.example' })
    const first = await until('first scan', () => worker.views.find((each) => each.lastScan))
    assert.equal(first.lastScan.status, 'ok', first.lastScan.errors.join())
    assert.equal(first.lastScan.baseline, true)
    const calls = readFileSync(join(sim.folder, 'glab.log'), 'utf8').trim().split('\n')
    assert.ok(calls.every((call) => call.startsWith('api --hostname gitlab.example ')), calls.join())
    assert.equal(existsSync(join(sim.folder, 'sent.log')), false)
    passed('naming a host starts its first scan, silently')

    await worker.stop()
    worker = await startWorker(sim.root, data)
    const restarted = await worker.panel('watch.get')
    assert.equal(restarted.host, 'gitlab.example')
    assert.equal(restarted.botId, 'bot-simule')
    assert.equal(restarted.lastScan.baseline, true)
    passed('the first host and bot survive a restart')
  } finally {
    await worker?.stop()
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

/** From an open merge request to its merge, with restarts of the worker in between. */
async function checkApprovalsAndMerges() {
  const sim = simulation()
  const data = {
    settings: { ...defaultSettings(), gitlabHost: 'gitlab.example', botId: 'bot-simule' },
    storage: {}
  }
  const sent = () => {
    const log = join(sim.folder, 'sent.log')
    return existsSync(log) ? readFileSync(log, 'utf8') : ''
  }
  const subjects = () => sent().match(/(?<=^--subject\n).*/gm) ?? []
  let worker
  const restart = async () => {
    await worker?.stop()
    worker = await startWorker(sim.root, data)
    await until('no scan', async () => !(await worker.panel('watch.get')).running)
  }
  const scanAfter = async (expected) => {
    for (const again of [false, true]) {
      const alerts = again ? 0 : expected
      assert.match(await worker.command('scan-now'), new RegExp(`, ${alerts} alertes? envoyées?\\.`))
      await restart()
    }
  }
  try {
    const approve = (...ids) => {
      const approvals = ids.map((id) => ({
        user: { id, username: 'marqueur-relecteur', name: 'MARQUEUR NOM' },
        approved_at: '2001-09-09T01:40:00.000Z'
      }))
      sim.write('approvals.json', JSON.stringify({ approved: true, approved_by: approvals }))
    }
    approve(5)
    await restart()
    await until('first scan', () => data.storage.lastScan)
    await scanAfter(0)
    passed('approvals given before the first scan stay silent')

    approve(5, 6)
    await scanAfter(1)
    assert.deepEqual(subjects(), ['GitLab projet 3 MR !10 : 1 nouvelle approbation'])
    passed('a new approval is handed to the bot once, restarts included')

    sim.write('mr.json', '')
    const closed = { ...MR, state: 'closed', merged_at: null, updated_at: '2001-09-09T01:46:40.000Z' }
    sim.write('merged.ndjson', JSON.stringify(closed))
    await scanAfter(0)
    passed('a closing without a merge stays silent')

    approve(5, 6, 1)
    const merged = { ...closed, state: 'merged', merged_at: closed.updated_at, merge_user: MR.author }
    sim.write('merged.ndjson', JSON.stringify(merged))
    assert.match(await worker.command('dry-run'), /1 alerte à envoyer/)
    const { lastDryRun } = await worker.panel('watch.get')
    assert.deepEqual(lastDryRun.alerts[0].headlines, ['1 nouvelle approbation', 'fusionnée'])
    await scanAfter(1)
    assert.equal(subjects().at(-1), 'GitLab projet 3 MR !10 : 1 nouvelle approbation, fusionnée')
    assert.equal(subjects().length, 2)
    assert.ok(sent().includes('Comptes qui ont approuvé : 1\n'), sent())
    assert.doesNotMatch(sent(), /marqueur/i)
    const calls = readFileSync(join(sim.folder, 'glab.log'), 'utf8').trim().split('\n')
    const reads = calls.filter((call) => call.startsWith('api --hostname gitlab.example --method GET '))
    assert.deepEqual(reads, calls)
    passed('a merge by the author between two scans is handed over once, with its last approval')
  } finally {
    await worker?.stop()
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

const OTHER_HOST = 'gitlab.autre.example:8443'

/** What the panel saves, as its requests reach the worker. */
async function checkSettings() {
  const sim = simulation()
  const data = {
    settings: { ...defaultSettings(), gitlabHost: 'gitlab.example', intervalMinutes: 5, botId: '' },
    storage: {}
  }
  const read = (name) => readFileSync(join(sim.folder, name), 'utf8')
  const state = (host) => join(sim.folder, 'state', host, '1/state.json')
  const note = (id) => JSON.stringify({ id, system: false, body: 'x', author: { id: 2, username: 'a' } })
  const minutesPlanned = ({ nextScanAt, lastScan }) =>
    Math.round((nextScanAt - lastScan.finishedAt) / 60_000)
  let worker
  try {
    worker = await startWorker(sim.root, data)
    await until('first scan', () => worker.views.find((each) => each.lastScan && !each.running))
    assert.equal(minutesPlanned(await worker.panel('watch.get')), 5)

    const saved = await worker.panel('settings.save', { intervalMinutes: 240 })
    assert.equal(minutesPlanned(saved), 240)
    assert.equal(data.settings.intervalMinutes, 240)
    worker.changeSetting('intervalMinutes', 60)
    await until('the plan to follow', () => minutesPlanned(worker.views.at(-1)) === 60)
    passed('a new interval, from the panel or from Orca settings, moves the next scan')

    for (const change of [{ intervalMinutes: 0 }, { intervalMinutes: 241 }, { host: 'https://x/' }]) {
      await assert.rejects(worker.panel('settings.save', change), /Indique un nom/)
    }
    assert.equal(data.settings.intervalMinutes, 60)
    assert.equal(data.settings.gitlabHost, 'gitlab.example')
    passed('a refused value is explained and not saved')

    sim.write('notes.ndjson', note(100))
    assert.match(await worker.command('scan-now'), /1 en attente/)
    const before = readFileSync(state('gitlab.example'))
    sim.write('glab.log', '')
    const moved = await worker.panel('settings.save', { host: OTHER_HOST })
    assert.equal(moved.lastScan, null)
    assert.equal(read('glab.log'), '', 'saving reads nothing')
    worker.changeSetting('botId', 'bot-simule')
    await until('the bot', () => worker.views.at(-1).botId === 'bot-simule')
    assert.match(await worker.command('scan-now'), /0 alerte envoyée. Premier relevé/)
    const calls = read('glab.log').trim().split('\n')
    assert.ok(calls.every((call) => call.startsWith(`api --hostname ${OTHER_HOST} `)), calls.join())
    assert.equal(existsSync(join(sim.folder, 'sent.log')), false)
    assert.ok(existsSync(state(OTHER_HOST.replace(':', '_'))))
    assert.deepEqual(readFileSync(state('gitlab.example')), before)
    passed('the next scan reads the new host, with its own first reading')

    await worker.stop()
    worker = await startWorker(sim.root, data)
    const restarted = await worker.panel('watch.get')
    assert.equal(restarted.host, OTHER_HOST)
    assert.equal(restarted.intervalMinutes, 60)
    assert.equal(minutesPlanned(restarted), 60)
    passed('host, interval and plan survive a restart')

    const back = await worker.panel('settings.save', { host: 'gitlab.example' })
    assert.equal(back.lastScan.pending, 1)
    assert.match(await worker.command('scan-now'), /1 alerte envoyée/)
    assert.equal(read('sent.log').split('--type\nhandoff\n').length - 1, 1)
    passed('the alerts of a host wait until it is selected again')
  } finally {
    await worker?.stop()
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

/** Projects and pins chosen in the panel, as the worker hands them to the engine. */
async function checkScope() {
  const sim = simulation()
  const data = {
    settings: { ...defaultSettings(), gitlabHost: 'gitlab.example', botId: 'bot-simule' },
    storage: {}
  }
  const read = (name) => readFileSync(join(sim.folder, name), 'utf8')
  const scope = {
    projects: [{ path: 'g/sub/p', everyone: true, label: 'type::bug' }],
    pins: ['autre/depot!40'],
    excludeArchived: true
  }
  let worker
  try {
    worker = await startWorker(sim.root, data)
    await until('first scan', () => worker.views.find((each) => each.lastScan && !each.running))
    await assert.rejects(
      worker.panel('scope.save', { host: OTHER_HOST, scope }),
      /L'hôte GitLab a changé/
    )
    const wrong = { ...scope, pins: ['x'] }
    await assert.rejects(worker.panel('scope.save', { host: 'gitlab.example', scope: wrong }))
    assert.equal(data.storage.scopes, undefined)
    sim.write('glab.log', '')
    const saved = await worker.panel('scope.save', { host: 'gitlab.example', scope })
    assert.deepEqual(saved.scope, scope)
    assert.deepEqual(data.storage.scopes, { 'gitlab.example': scope })
    assert.equal(read('glab.log'), '', 'saving reads nothing')
    passed('a scope is checked against the host in use and saved without reading GitLab')

    // Once a project is named, the user's own count only there: their merge request is elsewhere.
    assert.match(
      await worker.command('scan-now'),
      /0 MR, 0 à relire, 2 autres suivies, 0 alerte envoyée\. Premier relevé/
    )
    const { lastScan } = await worker.panel('watch.get')
    assert.deepEqual(lastScan.attention, [
      {
        reference: 'autre/depot!40',
        url: 'https://gitlab.example/autre/depot/-/merge_requests/40',
        problems: ['conflit de fusion'],
        stale: false
      }
    ])
    const calls = read('glab.log')
    for (const endpoint of [
      'projects/g%2Fsub%2Fp',
      'projects/7/merge_requests?state=opened&labels=type%3A%3Abug&',
      'projects/autre%2Fdepot/merge_requests/40'
    ]) {
      assert.ok(calls.includes(endpoint), `${endpoint} in ${calls}`)
    }
    assert.equal(existsSync(join(sim.folder, 'sent.log')), false)
    passed('the next scan reads the project and the pin by their encoded paths, silently at first')

    sim.write(
      'followed-notes.ndjson',
      JSON.stringify({
        id: 300,
        system: false,
        body: 'MARQUEUR-NOTE',
        author: { id: 2, username: 'a' }
      })
    )
    assert.match(await worker.command('scan-now'), /1 alerte envoyée/)
    const sent = read('sent.log')
    assert.ok(sent.includes('--subject\nGitLab projet 7 MR !30 : 1 nouveau commentaire\n'), sent)
    assert.ok(sent.includes('une merge request que ton propriétaire suit.\n'), sent)
    assert.doesNotMatch(sent, /marqueur|type::bug/i)
    passed('news of a followed merge request of someone else reaches the bot, without GitLab text')

    const listed = async () =>
      (await worker.panel('watch.get')).lastScan.attention.map(({ reference, stale }) => [
        reference,
        stale
      ])
    sim.write('pinned.json', 'pas du JSON')
    assert.match(await worker.command('scan-now'), /1 erreur/)
    assert.deepEqual(await listed(), [['autre/depot!40', true]])
    sim.write('down', '')
    assert.match(await worker.command('scan-now'), /échec/)
    const failed = (await worker.panel('watch.get')).lastScan
    assert.equal(failed.status, 'failed')
    assert.deepEqual(await listed(), [['autre/depot!40', true]])
    assert.equal(typeof failed.attentionAt, 'number')
    rmSync(join(sim.folder, 'down'))
    passed('what needs the person stays shown as last known when a scan cannot read it')

    sim.write('pinned.json', JSON.stringify({ ...PINNED_MR, blocking_discussions_resolved: false }))
    sim.write('sent.log', '')
    assert.match(await worker.command('scan-now'), /1 alerte envoyée/)
    const told = read('sent.log')
    assert.ok(
      told.includes('--subject\nGitLab projet 9 MR !40 : discussions à résoudre avant la fusion\n'),
      told
    )
    assert.ok(told.includes('projects/9/merge_requests/40/discussions\n'), told)
    const { lastScan: blocked } = await worker.panel('watch.get')
    assert.deepEqual(blocked.attention[0].problems, [
      'conflit de fusion',
      'discussions à résoudre avant la fusion'
    ])
    assert.equal(blocked.attention[0].stale, false)
    assert.match(await worker.command('scan-now'), /0 alerte envoyée/)
    passed('blocking discussions of a pin are told once and listed, without GitLab text')

    await worker.stop()
    worker = await startWorker(sim.root, data)
    assert.deepEqual((await worker.panel('watch.get')).scope, scope)
    const empty = { projects: [], pins: [], excludeArchived: true }
    await worker.panel('scope.save', { host: 'gitlab.example', scope: empty })
    sim.write('glab.log', '')
    assert.match(await worker.command('scan-now'), /1 MR, 0 à relire, 0 alerte envoyée\./)
    assert.doesNotMatch(read('glab.log'), /projects\/7\/|autre%2Fdepot/)
    passed('the scope survives a restart, and emptying it stops reading what it named')
  } finally {
    await worker?.stop()
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

/** Archived projects left out by default, then included again, from the panel to the engine. */
async function checkArchived() {
  const sim = simulation()
  const data = {
    settings: { ...defaultSettings(), gitlabHost: 'gitlab.example', botId: '' },
    storage: {}
  }
  const read = (name) => (existsSync(join(sim.folder, name)) ? readFileSync(join(sim.folder, name), 'utf8') : '')
  const listings = () => read('glab.log').split('\n').filter((call) => / merge_requests\?scope=all/.test(call))
  const asked = () => read('glab.log').split('\n').filter((call) => /GET projects\/[0-9]+$/.test(call))
  const note = (id) => JSON.stringify({ id, system: false, body: 'MARQUEUR', author: { id: 2, username: 'a' } })
  const save = (scope) => worker.panel('scope.save', { host: 'gitlab.example', scope })
  const pinned = { projects: [], pins: ['autre/depot!40'], excludeArchived: true }
  let worker
  try {
    worker = await startWorker(sim.root, data)
    await until('first scan', () => worker.views.find((each) => each.lastScan && !each.running))
    assert.equal(listings().length, 3)
    assert.ok(listings().every((call) => call.includes('&non_archived=true&')), listings().join('\n'))
    assert.deepEqual(asked(), [], 'nothing to ask without a pin, project or alert')
    passed('without any setting, the listings across projects leave out archived ones')

    await save(pinned)
    assert.match(await worker.command('scan-now'), /1 autre suivie/)
    sim.write('notes.ndjson', note(100))
    assert.match(await worker.command('scan-now'), /2 en attente/)
    assert.equal(asked().length, 2, 'once per scan for the pin, alerts waiting included')

    sim.write('archived-9', '')
    sim.write('glab.log', '')
    worker.changeSetting('botId', 'bot-simule')
    await until('the bot', () => worker.views.at(-1).botId === 'bot-simule')
    assert.match(await worker.command('dry-run'), /1 MR, 0 à relire, 1 alerte à envoyer\./)
    const { lastDryRun } = await worker.panel('watch.get')
    assert.deepEqual(lastDryRun.alerts.map((alert) => alert.reference), ['g/p!10'])
    assert.match(await worker.command('scan-now'), /1 MR, 0 à relire, 1 alerte envoyée\./)
    const { lastScan } = await worker.panel('watch.get')
    assert.deepEqual([lastScan.attention, lastScan.attentionTotal, lastScan.pending], [[], 0, 0])
    assert.match(read('sent.log'), /MR !10 /)
    assert.doesNotMatch(read('sent.log'), /MR !40|marqueur/i)
    assert.deepEqual(asked(), [
      'api --hostname gitlab.example --method GET projects/9',
      'api --hostname gitlab.example --method GET projects/9'
    ])
    assert.ok(!read('glab.log').includes('projects/9/merge_requests/40/'), 'nothing of it read')
    passed('an archived pin is hidden, its waiting alert dropped, and the dry run agrees')

    await worker.stop()
    worker = await startWorker(sim.root, data)
    assert.deepEqual((await worker.panel('watch.get')).scope, pinned)
    const included = { ...pinned, excludeArchived: false }
    const saved = await save(included)
    assert.deepEqual([saved.scope, data.storage.scopes], [included, { 'gitlab.example': included }])
    sim.write('glab.log', '')
    sim.write('sent.log', '')
    assert.match(await worker.command('scan-now'), /1 autre suivie, 0 alerte envoyée\./)
    // Each listing, then the same without archived projects, to tell what was hidden: once.
    assert.deepEqual(
      listings().map((call) => call.match(/&non_archived=(true|false)&/)[1]),
      ['false', 'true', 'false', 'true', 'false', 'true'],
      listings().join('\n')
    )
    assert.deepEqual(asked(), [])
    const { lastScan: back } = await worker.panel('watch.get')
    assert.deepEqual(back.attention.map((item) => item.reference), ['autre/depot!40'])
    sim.write('notes.ndjson', [note(100), note(101)].join('\n'))
    assert.match(await worker.command('scan-now'), /2 alertes envoyées/)
    passed('including archived projects again shows the pin silently, then follows it')

    await worker.stop()
    worker = await startWorker(sim.root, data)
    assert.equal((await worker.panel('watch.get')).scope.excludeArchived, false)
    const other = await worker.panel('settings.save', { host: OTHER_HOST })
    assert.equal(other.scope.excludeArchived, true, 'another host keeps its own choice')
    await worker.panel('settings.save', { host: 'gitlab.example' })
    const alone = { projects: [], pins: [], excludeArchived: false }
    await save(alone)
    assert.deepEqual(data.storage.scopes, { 'gitlab.example': alone }, 'kept without anything else')
    sim.write('glab.log', '')
    sim.write('archived-3', '')
    assert.match(await worker.command('scan-now'), /1 MR, 0 à relire/)
    assert.ok(listings().every((call) => call.includes('&non_archived=false&')), listings().join('\n'))
    await save({ ...alone, excludeArchived: true })
    assert.deepEqual(data.storage.scopes, {}, 'the default leaves no entry')
    sim.write('glab.log', '')
    assert.match(await worker.command('scan-now'), /0 MR, 0 à relire, 0 alerte envoyée\./)
    assert.equal(asked().length, 1, 'asked once, though its merge request and alerts are gone')
    passed('the choice survives restarts, is kept per host even alone, and the default leaves no entry')
  } finally {
    await worker?.stop()
    rmSync(sim.folder, { recursive: true, force: true })
  }
}

if (process.versions.electron) {
  execFileSync(join(PLUGIN, 'bin/gitlab-mr-watch'), ['--version'])
  const real = process.argv.indexOf('--real')
  if (real !== -1) {
    await checkRealTools(process.argv[real + 1])
  } else {
    await checkNewInstallation()
    await checkSimulated()
    await checkApprovalsAndMerges()
    await checkSettings()
    await checkScope()
    await checkArchived()
  }
} else {
  // Orca's IPC serialization needs the same runtime on both ends.
  const { status } = spawnSync(ELECTRON, process.argv.slice(1), {
    env: { ...process.env, ELECTRON_RUN_AS_NODE: '1' },
    stdio: 'inherit'
  })
  process.exitCode = status ?? 1
}
