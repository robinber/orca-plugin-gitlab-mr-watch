import { afterEach, assert, hostError, mockHost, mountWorker, test, type TestWorker } from 'orca/testing'
import type { OrcaWorkerApi } from 'orca/worker'
import type { Engine, ScanOptions } from './engine'
import { HOST, report } from './fixtures'
import { DEFAULT_SCOPE } from './scope'
import type { Bot, ScanReport, WatchView } from './protocol'
import { startService, type Service } from './service'

type Pending = { options: ScanOptions; finish: (result: ScanReport | Error) => void }

/** Scans end when the test says so; `most` is how many ever ran at once. */
function fakeEngine(bots: Bot[] = []) {
  const started: Pending[] = []
  let active = 0
  const engine = {
    most: 0,
    stopped: false,
    started,
    scan: (options: ScanOptions) =>
      new Promise<ScanReport>((resolve, reject) => {
        active += 1
        engine.most = Math.max(engine.most, active)
        const finish = (result: ScanReport | Error): void => {
          active -= 1
          if (result instanceof Error) {
            reject(result)
          } else {
            resolve(result)
          }
        }
        started.push({ options, finish })
      }),
    bots: async () => bots,
    stop: async () => {
      engine.stopped = true
    }
  }
  return engine satisfies Engine
}

let worker: TestWorker | undefined
/** What Orca gave the worker; its settings stand for Orca's own, which tell the worker too. */
let orcaApi: OrcaWorkerApi | undefined
afterEach(async () => {
  await worker?.deactivate()
  worker = undefined
})

async function start(
  engine: Engine,
  options: {
    settings?: Record<string, string | number>
    lastScan?: ScanReport
    storage?: Record<string, unknown>
    results?: Record<string, unknown>
  } = {}
) {
  const storage = {
    ...(options.lastScan ? { lastScan: [options.lastScan] } : {}),
    ...options.storage
  }
  const host = mockHost({
    settings: { gitlabHost: HOST, intervalMinutes: 5, botId: '', ...options.settings },
    ...(Object.keys(storage).length > 0 ? { storage } : {}),
    ...(options.results ? { results: options.results } : {})
  })
  let service: Service | undefined
  worker = await mountWorker(
    {
      default: async (orca: OrcaWorkerApi) => {
        orcaApi = orca
        service = await startService(orca, engine)
      },
      deactivate: () => service?.stop()
    },
    { host }
  )
  return worker
}

const statusBar = (mounted: TestWorker) =>
  mounted.host.callsOf('statusBar.update') as Record<string, unknown>[]

/** Lets the promises a finished scan resolves run. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 5))

test('a manual scan passes the settings and shows its result', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { settings: { botId: 'bot-a' } })
  const started = await mounted.request('watch.scan', { mode: 'live' })
  assert.equal(started.running, 'live')
  assert.deepEqual(engine.started[0]?.options, {
    host: HOST,
    botId: 'bot-a',
    dryRun: false,
    scope: DEFAULT_SCOPE
  })
  assert.equal(statusBar(mounted).at(-1)?.['text'], 'MR …')

  engine.started[0]?.finish(report({ pending: 2, status: 'partial' }))
  await settle()
  const after = await mounted.request('watch.get')
  assert.equal(after.running, null)
  assert.equal(after.lastScan?.pending, 2)
  const item = statusBar(mounted).at(-1)
  assert.match(String(item?.['text']), /^MR \d\d:\d\d · 2 en attente$/)
  assert.equal(item?.['tone'], 'warning')
  assert.equal(mounted.posts.at(-1)?.event, 'watch.changed')
  assert.deepEqual(mounted.refusals, [])
})

test('requests during a scan join it instead of overlapping', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine)
  await mounted.request('watch.scan', { mode: 'live' })
  await mounted.request('watch.scan', { mode: 'live' })
  await mounted.request('watch.scan', { mode: 'dryRun' })
  const command = mounted.command('scan-now')
  assert.equal(await mounted.command('dry-run'), 'Un autre scan est en cours.')
  engine.started[0]?.finish(report())
  assert.match(String(await command), /3 MR, 1 à relire, 0 alerte envoyée\./)
  assert.equal(engine.started.length, 1)
  assert.equal(engine.most, 1)
})

test('a dry run keeps the last real scan', async () => {
  const engine = fakeEngine()
  const lastScan = report({ finishedAt: 1_000 })
  const mounted = await start(engine, { lastScan })
  await mounted.request('watch.scan', { mode: 'dryRun' })
  assert.equal(engine.started[0]?.options.dryRun, true)
  engine.started[0]?.finish(report({ dryRun: true }))
  await settle()
  const after = await mounted.request('watch.get')
  assert.equal(after.lastScan?.finishedAt, 1_000)
  assert.equal(after.lastDryRun?.dryRun, true)
  assert.deepEqual(mounted.host.data().storage, { lastScan: [lastScan] })
})

test('a failing engine is shown and keeps the count of waiting alerts', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report({ pending: 4 }) })
  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[0]?.finish(new Error('moteur absent'))
  await settle()
  const after = await mounted.request('watch.get')
  assert.equal(after.lastScan?.status, 'failed')
  assert.equal(after.lastScan?.pending, 4)
  assert.deepEqual(after.lastScan?.errors, ['moteur absent'])
  assert.equal(statusBar(mounted).at(-1)?.['tone'], 'danger')
  assert.ok(after.nextScanAt, 'the next scan is planned')
})

test('a failed scan keeps what needed the person, as last known, until a scan reads it', async () => {
  const engine = fakeEngine()
  const attention = [{ reference: 'g/p!1', url: null, problems: ['conflit de fusion'] }]
  const lastScan = report({ finishedAt: 1_000, attention, attentionTotal: 3 })
  const mounted = await start(engine, { lastScan })
  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[0]?.finish(new Error('moteur absent'))
  await settle()
  const failed = (await mounted.request('watch.get')).lastScan
  assert.equal(failed?.status, 'failed')
  assert.deepEqual(failed?.attention, [{ ...attention[0], stale: true }])
  assert.deepEqual([failed?.attentionTotal, failed?.attentionAt], [3, 1_000])

  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[1]?.finish(report({ status: 'failed', errors: ['glab absent'] }))
  await settle()
  const again = (await mounted.request('watch.get')).lastScan
  assert.deepEqual(again?.attention, failed?.attention)
  assert.equal(again?.attentionAt, 1_000, 'still from the scan that read it')

  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[2]?.finish(report())
  await settle()
  const read = (await mounted.request('watch.get')).lastScan
  assert.deepEqual([read?.attention, read?.attentionAt], [[], undefined], 'resolved meanwhile')
})

test('a busy engine does not hide the last scan nor retry at once', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report({ finishedAt: 1_000 }) })
  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[0]?.finish(report({ status: 'busy' }))
  await settle()
  const after = await mounted.request('watch.get')
  assert.equal(after.lastScan?.finishedAt, 1_000)
  assert.ok((after.nextScanAt ?? 0) > Date.now() + 4 * 60_000)
})

test('the first scan is planned soon, the next ones from the last scan and the interval', async () => {
  const fresh = await start(fakeEngine())
  const soon = (await fresh.request('watch.get')).nextScanAt ?? 0
  assert.ok(soon <= Date.now() + 2_000)
  await fresh.deactivate()

  const finishedAt = Date.now() - 60_000
  const mounted = await start(fakeEngine(), {
    settings: { intervalMinutes: 10 },
    lastScan: report({ finishedAt })
  })
  const planned = (await mounted.request('watch.get')).nextScanAt ?? 0
  assert.ok(Math.abs(planned - (finishedAt + 10 * 60_000)) < 1_000)
})

test('a new installation reads nothing until a host is saved, then scans it soon', async () => {
  const engine = fakeEngine([{ id: 'bot-a', name: 'A', paused: false }])
  const mounted = await start(engine, { settings: { gitlabHost: ' ', botId: 'bot-a' } })
  const asked = await mounted.request('watch.scan', { mode: 'live' })
  assert.deepEqual([asked.host, asked.running, asked.nextScanAt], ['', null, null])
  for (const id of ['scan-now', 'dry-run']) {
    assert.match(String(await mounted.command(id)), /indique d'abord l'hôte GitLab/)
  }
  assert.match(String(statusBar(mounted).at(-1)?.['tooltip']), /indique d'abord l'hôte GitLab/)
  const interval = await mounted.request('settings.save', { intervalMinutes: 1 })
  assert.equal(interval.nextScanAt, null)
  assert.equal((await mounted.request('bots.list')).bots.length, 1, 'a bot can be chosen already')
  await new Promise((resolve) => setTimeout(resolve, 2_200))
  assert.equal(engine.started.length, 0)
  assert.deepEqual(mounted.host.data().storage, {})

  const saved = await mounted.request('settings.save', { host: HOST })
  assert.ok(saved.nextScanAt !== null && saved.nextScanAt <= Date.now() + 2_000)
  await new Promise((resolve) => setTimeout(resolve, 2_200))
  assert.deepEqual(
    engine.started.map(({ options }) => options),
    [{ host: HOST, botId: 'bot-a', dryRun: false, scope: DEFAULT_SCOPE }]
  )
})

test('removing the host in Orca settings drops the plan, and naming it again restores it', async () => {
  const finishedAt = Date.now() - 2 * MINUTE
  const mounted = await start(fakeEngine(), { lastScan: report({ finishedAt }) })
  await orcaApi?.settings.set('gitlabHost', '')
  await settle()
  const removed = await mounted.request('watch.get')
  assert.deepEqual([removed.host, removed.nextScanAt, removed.lastScan], ['', null, null])
  await orcaApi?.settings.set('gitlabHost', HOST)
  await settle()
  const restored = await mounted.request('watch.get')
  assert.equal(plannedAfter(restored, finishedAt), 5)
  assert.equal(restored.lastScan?.finishedAt, finishedAt)
})

test('a host removed during a scan plans no other', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report() })
  await mounted.request('watch.scan', { mode: 'live' })
  await orcaApi?.settings.set('gitlabHost', '')
  engine.started[0]?.finish(report())
  await settle()
  const view = await mounted.request('watch.get')
  assert.deepEqual([view.running, view.nextScanAt], [null, null])
})

test('periodic scans run while the worker does and stop with it', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, {
    lastScan: report({ finishedAt: Date.now() - 60 * 60_000 })
  })
  await new Promise((resolve) => setTimeout(resolve, 2_200))
  assert.equal(engine.started.length, 1)
  assert.equal(engine.started[0]?.options.dryRun, false)
  await mounted.deactivate()
  assert.equal(engine.stopped, true)
  const posts = mounted.posts.length
  engine.started[0]?.finish(report())
  await settle()
  assert.equal(mounted.posts.length, posts, 'nothing is shown after the stop')
})

test('lists the bots and follows the selected one', async () => {
  const bots = [{ id: 'bot-a', name: 'A', paused: false }]
  const engine = fakeEngine(bots)
  const mounted = await start(engine)
  assert.deepEqual(await mounted.request('bots.list'), { bots })
})

const MINUTE = 60_000
const OTHER = 'gitlab.other.example:8443'

/** The time between the last scan and the next one. */
function plannedAfter(view: WatchView, finishedAt: number): number {
  return Math.round(((view.nextScanAt ?? 0) - finishedAt) / MINUTE)
}

test('a saved interval is kept by Orca and plans the next scan from the last one', async () => {
  const finishedAt = Date.now() - 2 * MINUTE
  const settings = { intervalMinutes: 30, botId: 'bot-a' }
  const mounted = await start(fakeEngine(), { settings, lastScan: report({ finishedAt }) })
  assert.equal(plannedAfter(await mounted.request('watch.get'), finishedAt), 30)

  const saved = await mounted.request('settings.save', { intervalMinutes: 240 })
  assert.equal(saved.intervalMinutes, 240)
  assert.equal(plannedAfter(saved, finishedAt), 240)
  assert.deepEqual(mounted.host.callsOf('settings.set'), [{ key: 'intervalMinutes', value: 240 }])
  assert.deepEqual(mounted.host.data().settings, {
    gitlabHost: HOST,
    intervalMinutes: 240,
    botId: 'bot-a'
  })
  assert.deepEqual(mounted.posts.at(-1)?.payload, saved, 'open panels follow')

  // The last scan is already older than the new interval.
  const overdue = await mounted.request('settings.save', { intervalMinutes: 1 })
  assert.ok((overdue.nextScanAt ?? 0) <= Date.now() + 2_000)
})

test('a change made in Orca settings is followed like one of the panel', async () => {
  const finishedAt = Date.now() - 2 * MINUTE
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report({ finishedAt }) })
  await orcaApi?.settings.set('intervalMinutes', 120)
  await orcaApi?.settings.set('gitlabHost', OTHER)
  await settle()
  const view = await mounted.request('watch.get')
  assert.equal(plannedAfter(view, finishedAt), 120)
  assert.equal(view.host, OTHER)
  assert.deepEqual(mounted.posts.at(-1)?.payload, view)
  await mounted.request('watch.scan', { mode: 'live' })
  assert.equal(engine.started[0]?.options.host, OTHER)
})

test('a shortened interval scans on time, once, and the old plan is dropped', async () => {
  const engine = fakeEngine()
  const lastScan = report({ finishedAt: Date.now() - 2 * MINUTE })
  const mounted = await start(engine, { settings: { intervalMinutes: 30 }, lastScan })
  await mounted.request('settings.save', { intervalMinutes: 1 })
  await mounted.request('settings.save', { intervalMinutes: 60 })
  await mounted.request('settings.save', { intervalMinutes: 2 })
  await new Promise((resolve) => setTimeout(resolve, 2_200))
  assert.equal(engine.started.length, 1)

  engine.started[0]?.finish(report())
  await settle()
  const after = await mounted.request('watch.get')
  assert.equal(plannedAfter(after, Date.now()), 2)
})

test('an interval saved during a scan plans the one that follows', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report() })
  await mounted.request('watch.scan', { mode: 'live' })
  const saved = await mounted.request('settings.save', { intervalMinutes: 45 })
  assert.equal(saved.running, 'live')
  assert.equal(saved.nextScanAt, null)
  engine.started[0]?.finish(report())
  await settle()
  assert.equal(plannedAfter(await mounted.request('watch.get'), Date.now()), 45)
})

test('a saved interval and host survive a restart of the worker', async () => {
  const finishedAt = Date.now() - MINUTE
  const before = await start(fakeEngine(), { lastScan: report({ finishedAt }) })
  await before.request('settings.save', { host: OTHER, intervalMinutes: 20 })
  const { settings } = before.host.data()
  await before.deactivate()

  const after = await start(fakeEngine(), {
    settings: settings as Record<string, string | number>,
    lastScan: report({ finishedAt })
  })
  const view = await after.request('watch.get')
  assert.equal(view.host, OTHER)
  assert.equal(view.intervalMinutes, 20)
  assert.equal(plannedAfter(view, finishedAt), 20)
})

test('the next scan reads the saved host, with the same bot', async () => {
  const engine = fakeEngine()
  const lastScan = report({ pending: 3 })
  const mounted = await start(engine, { settings: { botId: 'bot-a' }, lastScan })
  const planned = (await mounted.request('watch.get')).nextScanAt

  const saved = await mounted.request('settings.save', { host: ' GitLab.Other.example:8443 ' })
  assert.equal(saved.host, OTHER)
  assert.equal(saved.lastScan, null, 'what the other host last gave is not shown')
  assert.equal(statusBar(mounted).at(-1)?.['text'], 'MR')
  assert.equal(engine.started.length, 0, 'saving starts no scan')
  assert.ok(Math.abs((saved.nextScanAt ?? 0) - (planned ?? 0)) < 1_000)
  assert.equal(mounted.host.data().settings['gitlabHost'], OTHER)
  assert.equal(mounted.host.data().settings['botId'], 'bot-a')

  await mounted.request('watch.scan', { mode: 'live' })
  assert.deepEqual(engine.started[0]?.options, {
    host: OTHER,
    botId: 'bot-a',
    dryRun: false,
    scope: DEFAULT_SCOPE
  })
})

test('each host keeps its own last scan and count of waiting alerts', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report({ pending: 3 }) })
  await mounted.request('settings.save', { host: OTHER })
  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[0]?.finish(new Error('glab : HTTP 401'))
  await settle()
  const failed = await mounted.request('watch.get')
  assert.equal(failed.lastScan?.status, 'failed')
  assert.equal(failed.lastScan?.pending, 0, 'the alerts of the other host are not its own')

  const back = await mounted.request('settings.save', { host: HOST })
  assert.equal(back.lastScan?.pending, 3)
  await mounted.request('watch.scan', { mode: 'live' })
  engine.started[1]?.finish(new Error('glab : HTTP 502'))
  await settle()
  assert.equal((await mounted.request('watch.get')).lastScan?.pending, 3)

  const stored = mounted.host.data().storage['lastScan'] as ScanReport[]
  assert.deepEqual(
    stored.map(({ host, pending }) => [host, pending]),
    [
      [HOST, 3],
      [OTHER, 0]
    ]
  )
  await mounted.deactivate()
  const restarted = await start(fakeEngine(), {
    settings: { gitlabHost: OTHER },
    storage: { lastScan: stored }
  })
  const view = await restarted.request('watch.get')
  assert.deepEqual(view.lastScan?.errors, ['glab : HTTP 401'])
})

test('a scan under way when the host changes stays with the host it reads', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report({ finishedAt: 1_000 }) })
  await mounted.request('watch.scan', { mode: 'live' })
  await mounted.request('settings.save', { host: OTHER })
  engine.started[0]?.finish(report({ pending: 2, status: 'partial' }))
  await settle()
  assert.equal(engine.most, 1)
  assert.equal((await mounted.request('watch.get')).lastScan, null)
  const back = await mounted.request('settings.save', { host: HOST })
  assert.equal(back.lastScan?.pending, 2)
})

test('a dry run is shown for the host it read', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report() })
  await mounted.request('watch.scan', { mode: 'dryRun' })
  engine.started[0]?.finish(report({ dryRun: true }))
  await settle()
  assert.equal((await mounted.request('settings.save', { host: OTHER })).lastDryRun, null)
  assert.ok((await mounted.request('settings.save', { host: HOST })).lastDryRun)
})

test('a refused value is explained and nothing is saved', async () => {
  const mounted = await start(fakeEngine(), { lastScan: report() })
  const before = await mounted.request('watch.get')
  for (const change of [
    { host: 'https://gitlab.example', intervalMinutes: 10 },
    { host: OTHER, intervalMinutes: 0 },
    { intervalMinutes: 241 },
    { intervalMinutes: 2.5 },
    { host: '' }
  ]) {
    await assert.rejects(mounted.request('settings.save', change), /Indique un nom/)
  }
  assert.deepEqual(mounted.host.callsOf('settings.set'), [])
  assert.deepEqual(await mounted.request('watch.get'), before)
})

test('a value Orca refuses is explained and leaves the plan as it was', async () => {
  const mounted = await start(fakeEngine(), {
    lastScan: report(),
    results: {
      'settings.set': () => {
        throw hostError('action_failed', 'disque plein')
      }
    }
  })
  const before = await mounted.request('watch.get')
  await assert.rejects(mounted.request('settings.save', { intervalMinutes: 60 }), /disque plein/)
  assert.deepEqual(await mounted.request('watch.get'), before)
})

test('a setting outside the range, or in capitals, is read safely', async () => {
  for (const intervalMinutes of [0, 241, 90_000, 2.5]) {
    const mounted = await start(fakeEngine(), {
      settings: { intervalMinutes, gitlabHost: ' GitLab.Example ' },
      lastScan: report()
    })
    const view = await mounted.request('watch.get')
    assert.equal(view.intervalMinutes, 5)
    assert.equal(view.host, HOST)
    assert.ok(view.lastScan)
    await mounted.deactivate()
  }
})

test('a stored report that cannot be shown is set aside, and the worker still starts', async () => {
  const { alerts: _alerts, ...withoutAlerts } = report()
  const { followed: _followed, attention: _attention, ...ofVersion040 } = report()
  const unreadable = [
    withoutAlerts,
    ofVersion040,
    report({ alerts: [{ reference: 'g/p!10', url: null, delivery: 'sent' }] as never }),
    report({ attention: [{ reference: 'g/p!10', url: null }] as never }),
    report({ status: 'unknown' as never })
  ]
  // A single report, as version 0.2.0 stored it, is not a list of them.
  for (const lastScan of [unreadable, report()]) {
    const mounted = await start(fakeEngine(), { storage: { lastScan } })
    assert.equal((await mounted.request('watch.get')).lastScan, null)
    assert.match(String(statusBar(mounted).at(-1)?.['tooltip']), /aucun scan/)
    await mounted.deactivate()
  }
})

test('the reports 0.5.0 and 0.6.0 stored are shown, a failed scan with its last list too', async () => {
  const printed: ScanReport = {
    status: 'partial',
    dryRun: false,
    host: HOST,
    finishedAt: 1_000,
    user: 'moi',
    baseline: false,
    authored: 2,
    reviews: 1,
    followed: 1,
    alerts: [
      {
        reference: 'g/p!10',
        url: 'https://gitlab.example/g/p/-/merge_requests/10',
        headlines: ['1 nouveau commentaire'],
        delivery: 'pending'
      }
    ],
    attention: [{ reference: 'g/p!10', url: null, problems: ['conflit de fusion'], stale: false }],
    attentionTotal: 1,
    pending: 1,
    recipient: { state: 'missing', id: 'bot-a' },
    errors: ['envoi de g/p!10 : refusé']
  }
  // The first build of 0.5.0 did not count what it listed, nor tell what it could not read again.
  const first: ScanReport = {
    ...printed,
    status: 'ok',
    host: 'premier.example',
    attention: [{ reference: 'g/p!10', url: null, problems: ['review attendue'] }],
    pending: 0,
    recipient: { state: 'available', id: 'bot-a', name: 'A' },
    errors: []
  }
  delete first.attentionTotal
  const failed: ScanReport = {
    status: 'failed',
    dryRun: false,
    host: 'echec.example',
    finishedAt: 2_000,
    user: null,
    baseline: false,
    authored: 0,
    reviews: 0,
    followed: 0,
    alerts: [],
    attention: [{ reference: 'g/p!10', url: null, problems: ['conflit de fusion'], stale: true }],
    attentionTotal: 3,
    attentionAt: 1_000,
    pending: 1,
    recipient: { state: 'notSelected' },
    errors: ['glab : HTTP 401']
  }
  const stored = [printed, first, failed]
  const mounted = await start(fakeEngine(), { storage: { lastScan: stored } })
  for (const lastScan of stored) {
    const view = await mounted.request('settings.save', { host: lastScan.host })
    assert.deepEqual(view.lastScan, lastScan)
  }
  assert.deepEqual(mounted.refusals, [])
})

const SCOPE = {
  projects: [
    { path: 'groupe/projet', everyone: true, label: 'type::bug' },
    { path: 'groupe/autre', everyone: false }
  ],
  pins: ['ailleurs/depot!12'],
  excludeArchived: true
}

test('a scope is kept per host, read by the next scan, and survives a restart', async () => {
  const engine = fakeEngine()
  const mounted = await start(engine, { lastScan: report() })
  const saved = await mounted.request('scope.save', { host: HOST, scope: SCOPE })
  assert.deepEqual(saved.scope, SCOPE)
  assert.equal(engine.started.length, 0, 'saving starts no scan')
  assert.deepEqual(mounted.posts.at(-1)?.payload, saved, 'open panels follow')
  await mounted.request('watch.scan', { mode: 'live' })
  assert.deepEqual(engine.started[0]?.options.scope, SCOPE)
  engine.started[0]?.finish(report())
  await settle()

  const other = await mounted.request('settings.save', { host: OTHER })
  assert.deepEqual(other.scope, DEFAULT_SCOPE, 'another host has its own')
  await mounted.request('watch.scan', { mode: 'dryRun' })
  assert.deepEqual(engine.started[1]?.options.scope, DEFAULT_SCOPE)
  engine.started[1]?.finish(report({ host: OTHER, dryRun: true }))
  await settle()
  assert.deepEqual((await mounted.request('settings.save', { host: HOST })).scope, SCOPE)

  const { storage } = mounted.host.data()
  assert.deepEqual(storage['scopes'], { [HOST]: SCOPE })
  await mounted.deactivate()
  const restarted = await start(fakeEngine(), { storage })
  assert.deepEqual((await restarted.request('watch.get')).scope, SCOPE)
})

test('an emptied scope follows the user everywhere again and leaves no entry', async () => {
  const mounted = await start(fakeEngine(), { storage: { scopes: { [HOST]: SCOPE } } })
  const emptied = await mounted.request('scope.save', { host: HOST, scope: DEFAULT_SCOPE })
  assert.deepEqual(emptied.scope, DEFAULT_SCOPE)
  assert.deepEqual(mounted.host.data().storage['scopes'], {})
})

test('a scope for another host, without one, or that the engine would refuse is not saved', async () => {
  const mounted = await start(fakeEngine(), { lastScan: report() })
  const before = await mounted.request('watch.get')
  await assert.rejects(
    mounted.request('scope.save', { host: OTHER, scope: SCOPE }),
    /L'hôte GitLab a changé/
  )
  const wrong: unknown[] = [
    { projects: [{ path: 'projet', everyone: false }], pins: [] },
    { projects: [{ path: 'g/p', everyone: false, label: 'bug' }], pins: [] },
    { projects: [{ path: 'g/p', everyone: true, label: 'a,b' }], pins: [] },
    {
      projects: [
        { path: 'g/p', everyone: true },
        { path: 'G/P', everyone: false }
      ],
      pins: []
    },
    { projects: [], pins: ['https://gitlab.example/g/p/-/merge_requests/1'] },
    { projects: [], pins: ['g/p!0'] },
    { projects: [], pins: ['g/p!1', 'G/p!1'] },
    { projects: [] },
    { projects: [], pins: Array.from({ length: 101 }, (_, index) => `g/p!${index + 1}`) }
  ]
  for (const scope of wrong) {
    await assert.rejects(mounted.request('scope.save', { host: HOST, scope: scope as never }))
  }
  assert.deepEqual(mounted.host.data().storage['scopes'], undefined)
  assert.deepEqual(await mounted.request('watch.get'), before)

  const hostless = await start(fakeEngine(), { settings: { gitlabHost: '' } })
  await assert.rejects(
    hostless.request('scope.save', { host: '', scope: SCOPE }),
    /indique d'abord l'hôte GitLab/
  )
})

test('including archived projects is kept per host without any project, and old scopes leave them out', async () => {
  const included = { ...DEFAULT_SCOPE, excludeArchived: false }
  const { excludeArchived: _, ...old } = SCOPE
  const engine = fakeEngine()
  const mounted = await start(engine, { storage: { scopes: { [OTHER]: old } } })
  const saved = await mounted.request('scope.save', { host: HOST, scope: included })
  assert.deepEqual(saved.scope, included)
  assert.deepEqual(
    mounted.host.data().storage['scopes'],
    { [HOST]: included, [OTHER]: SCOPE },
    'the old one is saved as it reads'
  )
  await mounted.request('watch.scan', { mode: 'dryRun' })
  assert.deepEqual(engine.started[0]?.options.scope, included)
  engine.started[0]?.finish(report({ dryRun: true }))
  await settle()

  const other = await mounted.request('settings.save', { host: OTHER })
  assert.deepEqual(other.scope, SCOPE, 'saved by 0.5.0: archived projects left out')
  await mounted.request('watch.scan', { mode: 'live' })
  assert.deepEqual(engine.started[1]?.options.scope, SCOPE)
  engine.started[1]?.finish(report({ host: OTHER }))
  await settle()

  const { storage } = mounted.host.data()
  await mounted.deactivate()
  const restarted = await start(fakeEngine(), { storage })
  assert.deepEqual((await restarted.request('watch.get')).scope, included)
  const back = await restarted.request('scope.save', { host: HOST, scope: DEFAULT_SCOPE })
  assert.deepEqual(back.scope, DEFAULT_SCOPE)
  assert.deepEqual(restarted.host.data().storage['scopes'], { [OTHER]: SCOPE })
})

test('a stored scope that does not read as one is set aside', async () => {
  const scopes = { [HOST]: { projects: [{ path: 'projet' }], pins: [] }, [OTHER]: SCOPE }
  const mounted = await start(fakeEngine(), { storage: { scopes } })
  assert.deepEqual((await mounted.request('watch.get')).scope, DEFAULT_SCOPE)
  assert.deepEqual((await mounted.request('settings.save', { host: OTHER })).scope, SCOPE)
})
