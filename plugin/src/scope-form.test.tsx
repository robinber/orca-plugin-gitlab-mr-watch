// The scope as a person edits it: the panel and the worker on one stand-in Orca, so what the panel
// saves is what the next scan passes to the engine.
import {
  afterEach,
  assert,
  mockHost,
  mount,
  mountWorker,
  test,
  type MockHost,
  type TestPanel,
  type TestWorker
} from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { Engine, ScanOptions } from './engine'
import { HOST, report, view } from './fixtures'
import * as panelModule from './panel'
import type { ScanReport } from './protocol'
import { DEFAULT_SCOPE, type Scope } from './scope'
import { startService, type Service } from './service'

const PROJECT_FIELD = { type: 'Input', label: 'Dépôt à suivre' }
const LABEL_FIELD = { type: 'Input', label: 'Label (facultatif)' }
const PIN_FIELD = { type: 'Input', label: 'MR à épingler' }
const EVERYONE = { type: 'Switch', label: 'Toutes les MR du dépôt, pas seulement les tiennes' }
const ARCHIVED = { type: 'Switch', label: 'Exclure les dépôts archivés' }
const FOLLOW = { type: 'Button', text: 'Suivre le dépôt' }
const PIN = { type: 'Button', text: 'Épingler' }

/** As saved: without the choice about archived projects before 0.6.0. */
type StoredScope = Omit<Scope, 'excludeArchived'> & { excludeArchived?: boolean }

let panel: TestPanel | undefined
let worker: TestWorker | undefined
afterEach(async () => {
  await panel?.unmount()
  await worker?.deactivate()
  panel = undefined
  worker = undefined
})

async function plugin(
  options: { lastScan?: ScanReport; scopes?: Record<string, StoredScope>; gitlabHost?: string } = {}
) {
  const scans: ScanOptions[] = []
  const engine: Engine = {
    scan: async (scan) => {
      scans.push(scan)
      return report({ host: scan.host })
    },
    bots: async () => [],
    stop: async () => undefined
  }
  const host = mockHost({
    settings: { gitlabHost: options.gitlabHost ?? HOST, intervalMinutes: 5, botId: '' },
    storage: {
      ...(options.lastScan ? { lastScan: options.lastScan } : {}),
      ...(options.scopes ? { scopes: options.scopes } : {})
    }
  })
  let service: Service | undefined
  worker = await mountWorker(
    {
      default: async (orca: OrcaWorkerApi) => {
        service = await startService(orca, engine)
      },
      deactivate: () => service?.stop()
    },
    { host }
  )
  return { host, worker, scans, panel: await open(host) }
}

async function open(host: MockHost): Promise<TestPanel> {
  await panel?.unmount()
  panel = await mount(panelModule, { host })
  assert.deepEqual(panel.errors, [])
  return panel
}

const errorOf = (shown: TestPanel, label: string) =>
  shown.find({ type: 'Field', label })?.props['error']
const stored = (host: MockHost) => host.data().storage['scopes']

test('a project and a pin given by their links are saved, shown, and read by the next scan', async () => {
  const { panel: shown, host, scans, worker: running } = await plugin({ lastScan: report() })
  assert.ok(shown.find({ text: /suivies dans tous les dépôts/ }))
  assert.equal(shown.find(LABEL_FIELD), null, 'a label narrows the merge requests of everyone only')
  await shown.type(PROJECT_FIELD, 'https://gitlab.example/groupe/projet/-/tree/main')
  await shown.toggle(EVERYONE)
  await shown.type(LABEL_FIELD, ' type::bug ')
  await shown.press(FOLLOW)
  await shown.type(PIN_FIELD, 'https://gitlab.example/ailleurs/depot/-/merge_requests/12#note_4', {
    submit: true
  })

  const scope: Scope = {
    projects: [{ path: 'groupe/projet', everyone: true, label: 'type::bug' }],
    pins: ['ailleurs/depot!12'],
    excludeArchived: true
  }
  assert.deepEqual(stored(host), { [HOST]: scope })
  assert.ok(shown.find({ text: /Toutes les MR avec le label type::bug/ }))
  assert.ok(shown.find({ text: /ne sont suivies que dans les dépôts ci-dessous/ }))
  assert.ok(shown.find({ text: 'ailleurs/depot!12' }))
  assert.deepEqual([shown.valueOf(PROJECT_FIELD), shown.valueOf(PIN_FIELD)], ['', ''])
  assert.equal(shown.valueOf(EVERYONE), false)
  assert.equal(scans.length, 0, 'saving reads nothing by itself')

  await shown.press({ text: 'Scanner maintenant' })
  assert.deepEqual(
    scans.map((scan) => scan.scope),
    [scope]
  )
  const reopened = await open(host)
  assert.ok(reopened.find({ text: 'ailleurs/depot!12' }))
  assert.deepEqual([...shown.refusals, ...running.refusals, ...shown.warnings], [])
})

test('mistakes stay on their field, as typed, and nothing is saved', async () => {
  const scopes = { [HOST]: { projects: [{ path: 'g/p', everyone: false }], pins: [] } }
  const { panel: shown, host } = await plugin({ scopes })
  await shown.type(PROJECT_FIELD, 'https://gitlab.other.example/g/q', { submit: true })
  assert.match(String(errorOf(shown, 'Dépôt à suivre')), /pas sur gitlab\.example/)
  await shown.type(PROJECT_FIELD, 'G/P', { replace: true, submit: true })
  assert.match(String(errorOf(shown, 'Dépôt à suivre')), /déjà suivi/)
  await shown.type(PROJECT_FIELD, 'g/q', { replace: true })
  assert.equal(errorOf(shown, 'Dépôt à suivre'), undefined, 'typing clears it')
  await shown.toggle(EVERYONE)
  await shown.type(LABEL_FIELD, 'a,b', { submit: true })
  assert.match(String(errorOf(shown, 'Label (facultatif)')), /sans virgule/)
  await shown.type(PIN_FIELD, 'https://gitlab.example/g/p/-/issues/3', { submit: true })
  assert.match(String(errorOf(shown, 'MR à épingler')), /lien d'une merge request/)
  assert.equal(shown.valueOf(PIN_FIELD), 'https://gitlab.example/g/p/-/issues/3')
  assert.deepEqual(stored(host), scopes)
})

test('a project or a pin is removed at once, and an empty scope follows the user everywhere', async () => {
  const scope: Scope = {
    projects: [{ path: 'g/p', everyone: false }],
    pins: ['g/q!3'],
    excludeArchived: true
  }
  const { panel: shown, host } = await plugin({ scopes: { [HOST]: scope } })
  assert.ok(shown.find({ text: 'Tes MR et tes reviews' }))
  await shown.press({ type: 'IconButton', label: 'Désépingler g/q!3' })
  assert.deepEqual(stored(host), { [HOST]: { ...scope, pins: [] } })
  await shown.press({ type: 'IconButton', label: 'Ne plus suivre g/p' })
  assert.deepEqual(stored(host), {})
  assert.ok(shown.find({ text: /suivies dans tous les dépôts/ }))
})

test('the scope belongs to the host shown, and none is edited without a host', async () => {
  const scope: Scope = { projects: [], pins: ['g/q!3'], excludeArchived: true }
  const { panel: shown } = await plugin({ gitlabHost: '', scopes: { [HOST]: scope } })
  assert.equal(shown.find(PIN_FIELD), null)
  const { panel: other } = await plugin({
    gitlabHost: 'gitlab.other.example',
    scopes: { [HOST]: scope }
  })
  assert.equal(other.find({ text: 'g/q!3' }), null)
  assert.equal(
    other.find(PIN_FIELD)?.props['placeholder'],
    'https://gitlab.other.example/groupe/projet/-/merge_requests/12'
  )
})

test('what still needs attention is listed with its problems and link', async () => {
  const attention = [
    {
      reference: 'groupe/projet!12',
      url: 'https://gitlab.example/groupe/projet/-/merge_requests/12',
      problems: ['pipeline 7 en échec', 'conflit de fusion']
    },
    { reference: 'projet 3 !4', url: null, problems: ['review attendue'] }
  ]
  const { panel: shown } = await plugin({ lastScan: report({ attention, followed: 2 }) })
  assert.ok(shown.find({ type: 'Card', label: 'À traiter' }))
  assert.ok(shown.find({ text: /pipeline 7 en échec, conflit de fusion/ }))
  assert.ok(shown.find({ text: /3 MR, 1 à relire, 2 autres suivies/ }))
  await shown.press({ type: 'ListItem', text: /^groupe\/projet!12/ })
  assert.deepEqual(shown.host.callsOf('shell.openExternal').length, 1)
  assert.deepEqual(shown.refusals, [])
  await shown.post('watch.changed', view({ lastScan: report() }))
  assert.equal(shown.find({ type: 'Card', label: 'À traiter' }), null)
})

test('a report of version 0.4.0, without what came later, still shows', async () => {
  const old = report()
  delete old.followed
  delete old.attention
  const { panel: shown } = await plugin({ lastScan: old })
  assert.ok(shown.find({ text: /3 MR, 1 à relire, 0 alerte envoyée\./ }))
  assert.equal(shown.find({ type: 'Card', label: 'À traiter' }), null)
  assert.deepEqual(DEFAULT_SCOPE, { projects: [], pins: [], excludeArchived: true })
})

test('archived projects are left out by default, and the choice is kept per host on its own', async () => {
  // Saved by 0.5.0, without the choice: archived projects are left out all the same.
  const old = { projects: [], pins: ['g/q!3'] }
  const { panel: shown, host, scans } = await plugin({ lastScan: report(), scopes: { [HOST]: old } })
  assert.equal(shown.valueOf(ARCHIVED), true)
  assert.ok(shown.find({ text: /dépôts archivés ne sont ni affichées ni signalées/ }))
  assert.ok(shown.find({ text: /restent enregistrés/ }))

  await shown.toggle(ARCHIVED)
  const included: Scope = { projects: [], pins: ['g/q!3'], excludeArchived: false }
  assert.deepEqual(stored(host), { [HOST]: included })
  assert.equal(shown.valueOf(ARCHIVED), false)
  assert.ok(shown.find({ text: /dépôts archivés sont suivies comme les autres/ }))
  assert.ok(shown.find({ text: 'g/q!3' }), 'the pin stays')
  assert.equal(scans.length, 0, 'saving reads nothing by itself')

  // Without any project or pin, the choice is still kept.
  await shown.press({ type: 'IconButton', label: 'Désépingler g/q!3' })
  const alone: Scope = { projects: [], pins: [], excludeArchived: false }
  assert.deepEqual(stored(host), { [HOST]: alone })
  await shown.press({ text: 'Scanner maintenant' })
  assert.deepEqual(
    scans.map((scan) => scan.scope),
    [alone]
  )
  assert.equal((await open(host)).valueOf(ARCHIVED), false, 'kept when the panel reopens')

  const { panel: other } = await plugin({
    gitlabHost: 'gitlab.other.example',
    scopes: stored(host) as Record<string, StoredScope>
  })
  assert.equal(other.valueOf(ARCHIVED), true, 'another host has its own')

  const reopened = await open(host)
  await reopened.toggle(ARCHIVED)
  assert.deepEqual(stored(host), {}, 'back to the default, nothing is left')
  assert.deepEqual([...reopened.refusals, ...reopened.warnings], [])
})
