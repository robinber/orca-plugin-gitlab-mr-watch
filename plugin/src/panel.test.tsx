import { afterEach, assert, hostError, mockHost, mount, test, type TestPanel } from 'orca/testing'
import { report, view } from './fixtures'
import * as panelModule from './panel'
import type { Bot, WatchView } from './protocol'

const BOTS: Bot[] = [
  { id: 'id-alpha', name: 'Alpha', paused: false },
  { id: 'id-bravo', name: 'Bravo', paused: true }
]

let panel: TestPanel | undefined
afterEach(() => panel?.unmount())

async function open(current: WatchView, bots: () => { bots: Bot[] } = () => ({ bots: BOTS })) {
  const scans: string[] = []
  const host = mockHost({
    requests: {
      'watch.get': () => current,
      'watch.scan': ({ mode }) => {
        scans.push(mode)
        return { ...current, running: mode }
      },
      'bots.list': bots
    },
    settings: { botId: current.botId }
  })
  panel = await mount(panelModule, { host })
  assert.deepEqual(panel.errors, [])
  return { panel, host, scans }
}

const notice = (shown: TestPanel, text: RegExp) => shown.find({ type: 'Callout', text })

test('lists the bots by name when it opens and saves the stable id', async () => {
  const { panel: shown, host } = await open(view())
  assert.ok(notice(shown, /Aucun bot choisi|Choisis un bot/))
  await shown.select({ label: 'Bot destinataire' }, 'id-alpha')
  assert.equal(host.data().settings['botId'], 'id-alpha')
  assert.deepEqual(shown.refusals, [])
})

test('a new installation asks for the host and offers no scan', async () => {
  const { panel: shown } = await open(view({ botId: 'id-alpha', host: '', lastScan: null }))
  assert.ok(notice(shown, /Hôte GitLab à indiquer.*gitlab\.example\.com/))
  for (const text of ['Scanner maintenant', 'Scan à blanc']) {
    assert.equal(shown.find({ type: 'Button', text })?.disabled, true, text)
  }
  await shown.post('watch.changed', view({ botId: 'id-alpha' }))
  assert.equal(shown.find({ type: 'Callout' }), null)
  assert.equal(shown.find({ type: 'Button', text: 'Scanner maintenant' })?.disabled, false)
})

test('a usable selection needs no notice', async () => {
  const { panel: shown } = await open(view({ botId: 'id-alpha' }))
  assert.equal(shown.valueOf({ label: 'Bot destinataire' }), 'id-alpha')
  assert.equal(shown.find({ type: 'Callout' }), null)
})

test('a bot that is gone stays visible and is explained, with the waiting alerts', async () => {
  const lastScan = report({ pending: 3 })
  const { panel: shown } = await open(view({ botId: 'id-old', lastScan }))
  assert.equal(shown.valueOf({ label: 'Bot destinataire' }), 'id-old')
  assert.ok(notice(shown, /id-old.*n'existe plus.*Les alertes attendent \(3\)/))
})

test('a paused bot is explained', async () => {
  const { panel: shown } = await open(view({ botId: 'id-bravo' }))
  assert.ok(notice(shown, /Réactive-le/))
})

test('an unreadable bot list is explained and can be retried', async () => {
  let down = true
  const { panel: shown } = await open(view({ botId: 'id-alpha' }), () => {
    if (down) {
      throw hostError('action_failed', 'orca est arrêté')
    }
    return { bots: BOTS }
  })
  assert.ok(notice(shown, /orca est arrêté.*Le choix enregistré est conservé/))
  down = false
  await shown.press({ text: 'Actualiser' })
  assert.equal(shown.find({ type: 'Callout' }), null)
})

test('starts scans and shows their results as the worker reports them', async () => {
  const { panel: shown, scans } = await open(view({ botId: 'id-alpha', lastScan: null }))
  await shown.press({ text: 'Scanner maintenant' })
  assert.deepEqual(scans, ['live'])
  assert.ok(shown.find({ type: 'Spinner' }))

  const alerts = [
    {
      reference: 'g/p!1',
      url: 'https://gitlab.example/g/p/-/merge_requests/1',
      headlines: ['1 nouveau commentaire'],
      delivery: 'pending' as const
    }
  ]
  const lastScan = report({ status: 'partial', alerts, pending: 1, errors: ['pipeline illisible'] })
  await shown.post('watch.changed', view({ botId: 'id-alpha', lastScan }))
  assert.equal(shown.find({ type: 'Spinner' }), null)
  assert.ok(shown.find({ text: /1 nouveau commentaire — en attente/ }))
  assert.ok(notice(shown, /pipeline illisible/))
  assert.deepEqual(shown.errors, [])
  assert.deepEqual(shown.warnings, [])

  const unlinked = [{ ...alerts[0]!, reference: 'projet 3 !2', url: null }]
  const withoutLink = report({ alerts: unlinked, pending: 1 })
  await shown.post('watch.changed', view({ botId: 'id-alpha', lastScan: withoutLink }))
  assert.ok(shown.find({ text: /projet 3 !2/ }))
  assert.deepEqual(shown.errors, [])
})
