// The panel and the worker on one stand-in Orca, so what the panel saves is what the worker reads.
import {
  afterEach,
  assert,
  hostError,
  mockHost,
  mount,
  mountWorker,
  test,
  type MockHost,
  type TestPanel,
  type TestQuery,
  type TestWorker
} from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { Engine, ScanOptions } from './engine'
import { HOST, report, view } from './fixtures'
import { DEFAULT_SCOPE } from './scope'
import * as panelModule from './panel'
import type { ScanReport, SettingsChange, WatchView } from './protocol'
import { startService, type Service } from './service'

const OTHER = 'gitlab.other.example'
const HOST_FIELD = { type: 'Input', label: 'Hôte GitLab' }
const INTERVAL_FIELD = { type: 'Input', label: 'Intervalle de scan (minutes)' }
const SAVE = { type: 'Button', text: 'Enregistrer' }
const CANCEL = { type: 'Button', text: 'Annuler' }

let panel: TestPanel | undefined
let worker: TestWorker | undefined
afterEach(async () => {
  await panel?.unmount()
  await worker?.deactivate()
  panel = undefined
  worker = undefined
})

/** A whole plugin: settings in `host`, the worker, and scans that end at once. */
async function plugin(
  lastScan: ScanReport | null,
  settings: Record<string, string | number> = {}
) {
  const scans: ScanOptions[] = []
  const engine: Engine = {
    scan: async (options) => {
      scans.push(options)
      return report({ host: options.host, user: `moi-${options.host}` })
    },
    bots: async () => [{ id: 'id-bravo', name: 'Bravo', paused: false }],
    stop: async () => undefined
  }
  const host = mockHost({
    settings: { gitlabHost: HOST, intervalMinutes: 5, botId: 'id-bravo', ...settings },
    storage: lastScan ? { lastScan: [lastScan] } : {}
  })
  let service: Service | undefined
  // Being on the same host, it answers the panel's requests.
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

/** The panel alone, with a worker that answers as told. */
async function panelWith(current: WatchView, save: (change: SettingsChange) => WatchView) {
  const changes: SettingsChange[] = []
  const host = mockHost({
    requests: {
      'watch.get': current,
      'bots.list': { bots: [] },
      'settings.save': (change: SettingsChange) => {
        changes.push(change)
        return save(change)
      }
    }
  })
  return { panel: await open(host), changes }
}

function shownValues(shown: TestPanel): unknown[] {
  return [shown.valueOf(HOST_FIELD), shown.valueOf(INTERVAL_FIELD)]
}

const errorOf = (shown: TestPanel, label: string) =>
  shown.find({ type: 'Field', label })?.props['error']
const notice = (shown: TestPanel, text: RegExp) => shown.find({ type: 'Callout', text })
const isDisabled = (shown: TestPanel) => shown.find(SAVE)?.disabled

test('the fields hold the settings in use, next to the bot', async () => {
  const { panel: shown } = await plugin(report(), { intervalMinutes: 15 })
  assert.deepEqual(shownValues(shown), [HOST, '15'])
  assert.equal(shown.valueOf({ label: 'Bot destinataire' }), 'id-bravo')
  assert.equal(isDisabled(shown), true, 'there is nothing to save')
  assert.equal(shown.find(CANCEL), null)
  const block = (query: TestQuery) => shown.find(query)?.path.split('/').slice(0, 3).join('/')
  assert.equal(block({ type: 'Select' }), '#0/#2/#0')
  assert.equal(block(HOST_FIELD), '#0/#2/#1', 'right after the bot')
  assert.equal(block(INTERVAL_FIELD), '#0/#2/#1')
  assert.deepEqual(shown.warnings, [])
})

test('both settings are saved, confirmed, used by the worker and there when it reopens', async () => {
  const { panel: shown, host, worker: running, scans } = await plugin(report({ pending: 2 }))
  await shown.type(HOST_FIELD, `  GitLab.Other.example`, { replace: true })
  await shown.type(INTERVAL_FIELD, '30', { replace: true })
  assert.equal(host.data().settings['gitlabHost'], HOST, 'nothing is saved while typing')
  await shown.press(SAVE)

  assert.deepEqual(host.data().settings, {
    gitlabHost: OTHER,
    intervalMinutes: 30,
    botId: 'id-bravo'
  })
  assert.deepEqual(shownValues(shown), [OTHER, '30'])
  assert.ok(notice(shown, /Réglages enregistrés.*sur gitlab\.other\.example, puis toutes les 30 min/))
  assert.ok(notice(shown, /en attente sur gitlab\.example \(2\) y restent/))
  assert.equal(isDisabled(shown), true)
  assert.equal(shown.valueOf({ label: 'Bot destinataire' }), 'id-bravo')
  assert.ok(shown.find({ text: /Aucun scan de cet hôte/ }))
  const { nextScanAt } = await running.request('watch.get')
  assert.ok((nextScanAt ?? 0) > Date.now() + 29 * 60_000, 'the new interval is planned')

  const reopened = await open(host)
  assert.deepEqual(shownValues(reopened), [OTHER, '30'])
  assert.equal(notice(reopened, /Réglages enregistrés/), null)
  await reopened.press({ text: 'Scanner maintenant' })
  assert.deepEqual(scans, [{ host: OTHER, botId: 'id-bravo', dryRun: false, scope: DEFAULT_SCOPE }])
  assert.deepEqual([...shown.errors, ...reopened.errors], [])
  assert.deepEqual([...shown.refusals, ...reopened.refusals, ...running.refusals], [])
})

test('a new installation starts empty, with an example, until a host is saved', async () => {
  const { panel: shown, host, worker: running, scans } = await plugin(null, { gitlabHost: '' })
  assert.deepEqual(shownValues(shown), ['', '5'])
  assert.equal(shown.find(HOST_FIELD)?.props['placeholder'], 'gitlab.example.com')
  assert.equal(errorOf(shown, 'Hôte GitLab'), undefined, 'not having one yet is no mistake')
  assert.equal(isDisabled(shown), true)

  await shown.type(INTERVAL_FIELD, '30', { replace: true, submit: true })
  assert.ok(notice(shown, /Réglages enregistrés.*Aucun scan tant que/))
  await shown.type(HOST_FIELD, 'https://gitlab.example/', { replace: true, submit: true })
  assert.match(String(errorOf(shown, 'Hôte GitLab')), /sans https:\/\/ ni chemin/)
  assert.equal((await running.request('watch.get')).nextScanAt, null)
  assert.equal(host.data().settings['gitlabHost'], '')

  await shown.type(HOST_FIELD, HOST, { replace: true, submit: true })
  assert.equal(host.data().settings['gitlabHost'], HOST)
  assert.ok(notice(shown, /Prochain scan vers .*sur gitlab\.example, puis toutes les 30 min/))
  assert.deepEqual(shownValues(await open(host)), [HOST, '30'])
  assert.deepEqual(scans, [], 'saving reads nothing by itself')
  assert.deepEqual([...shown.errors, ...running.refusals], [])
})

test('only the edited setting is written', async () => {
  const { panel: shown, host } = await plugin(report())
  await shown.type(INTERVAL_FIELD, '240', { replace: true, submit: true })
  assert.deepEqual(host.callsOf('settings.set'), [{ key: 'intervalMinutes', value: 240 }])
  assert.deepEqual(shownValues(shown), [HOST, '240'])
})

test('mistakes are explained on their field, kept as typed and never saved', async () => {
  const { panel: shown, host } = await plugin(report())
  await shown.type(HOST_FIELD, `https://${OTHER}/`, { replace: true })
  await shown.type(INTERVAL_FIELD, '241', { replace: true })
  assert.equal(errorOf(shown, 'Hôte GitLab'), undefined, 'typing is not interrupted')
  await shown.press(SAVE)
  assert.match(String(errorOf(shown, 'Hôte GitLab')), /sans https:\/\/ ni chemin/)
  assert.match(String(errorOf(shown, 'Intervalle de scan (minutes)')), /de 1 à 240/)
  assert.equal(shown.find(HOST_FIELD)?.props['invalid'], true)
  assert.deepEqual(shownValues(shown), [`https://${OTHER}/`, '241'])
  assert.equal(notice(shown, /Réglages enregistrés/), null)

  await shown.type(HOST_FIELD, OTHER, { replace: true })
  assert.equal(errorOf(shown, 'Hôte GitLab'), undefined, 'a corrected field is cleared')
  for (const text of ['', '0', '-1', '2.5', 'dix']) {
    await shown.type(INTERVAL_FIELD, text, { replace: true, submit: true })
    assert.match(String(errorOf(shown, 'Intervalle de scan (minutes)')), /de 1 à 240/, text)
  }
  assert.deepEqual(host.callsOf('settings.set'), [])

  await shown.type(INTERVAL_FIELD, '1', { replace: true, submit: true })
  assert.deepEqual(shownValues(shown), [OTHER, '1'])
  assert.deepEqual(host.callsOf('settings.set'), [
    { key: 'gitlabHost', value: OTHER },
    { key: 'intervalMinutes', value: 1 }
  ])
  assert.ok(notice(shown, /Réglages enregistrés/))
  assert.deepEqual(shown.errors, [])
})

test('cancelling brings back the settings in use', async () => {
  const { panel: shown, host } = await plugin(report())
  await shown.type(HOST_FIELD, 'pas un hôte', { replace: true })
  await shown.press(SAVE)
  await shown.press(CANCEL)
  assert.deepEqual(shownValues(shown), [HOST, '5'])
  assert.equal(errorOf(shown, 'Hôte GitLab'), undefined)
  assert.equal(shown.find(CANCEL), null)
  assert.deepEqual(host.callsOf('settings.set'), [])
})

test('what was typed but not saved does not survive closing', async () => {
  const { panel: shown, host } = await plugin(report())
  await shown.type(HOST_FIELD, OTHER, { replace: true })
  assert.deepEqual(shownValues(await open(host)), [HOST, '5'])
})

test('typing back the setting in use leaves nothing to save', async () => {
  const { panel: shown } = await plugin(report())
  await shown.type(INTERVAL_FIELD, '0')
  assert.equal(isDisabled(shown), false)
  await shown.type(INTERVAL_FIELD, '5', { replace: true })
  await shown.type(HOST_FIELD, HOST.toUpperCase(), { replace: true })
  assert.equal(isDisabled(shown), true)
})

test('a change made in Orca settings shows, without touching what is being typed', async () => {
  const { panel: shown, host } = await plugin(report())
  await shown.type(HOST_FIELD, 'gitlab.ty', { replace: true })
  await shown.post('watch.changed', view({ host: OTHER, intervalMinutes: 90, botId: 'id-bravo' }))
  assert.deepEqual(shownValues(shown), ['gitlab.ty', '90'])
  await shown.press(CANCEL)
  assert.deepEqual(shownValues(shown), [OTHER, '90'])
  assert.deepEqual(host.callsOf('settings.set'), [])
})

test('choosing a bot does not save what is being typed', async () => {
  const { panel: shown, host } = await plugin(report(), { botId: '' })
  await shown.type(INTERVAL_FIELD, '30', { replace: true })
  await shown.select({ label: 'Bot destinataire' }, 'id-bravo')
  assert.deepEqual(host.callsOf('settings.set'), [{ key: 'botId', value: 'id-bravo' }])
  assert.equal(shown.valueOf(INTERVAL_FIELD), '30')
})

test('a refused save keeps what was typed and can be tried again', async () => {
  let down = true
  const { panel: shown, changes } = await panelWith(view(), (change) => {
    if (down) {
      throw hostError('action_failed', 'disque plein')
    }
    return view(change)
  })
  await shown.type(INTERVAL_FIELD, '60', { replace: true })
  await shown.press(SAVE)
  assert.ok(notice(shown, /Enregistrement refusé, saisie conservée.*disque plein/))
  assert.deepEqual(shownValues(shown), [HOST, '60'])
  assert.equal(isDisabled(shown), false)

  down = false
  await shown.press(SAVE)
  assert.equal(notice(shown, /refusé/), null)
  assert.ok(notice(shown, /Réglages enregistrés/))
  assert.deepEqual(changes, [{ intervalMinutes: 60 }, { intervalMinutes: 60 }])
})

test('after a save that stopped half-way, only the rest is sent again', async () => {
  const { panel: shown, changes } = await panelWith(view(), () => {
    throw hostError('action_failed', 'disque plein')
  })
  await shown.type(HOST_FIELD, OTHER, { replace: true })
  await shown.type(INTERVAL_FIELD, '60', { replace: true })
  await shown.press(SAVE)
  await shown.post('watch.changed', view({ host: OTHER }))
  await shown.press(SAVE)
  assert.deepEqual(changes, [{ host: OTHER, intervalMinutes: 60 }, { intervalMinutes: 60 }])
})

test('a host Orca already holds but the engine refuses is explained, not in the way', async () => {
  const { panel: shown, changes } = await panelWith(view({ host: 'https://x' }), (change) =>
    view({ host: 'https://x', ...change })
  )
  assert.match(String(errorOf(shown, 'Hôte GitLab')), /sans https/)
  await shown.type(INTERVAL_FIELD, '10', { replace: true, submit: true })
  assert.deepEqual(changes, [{ intervalMinutes: 10 }])
})
