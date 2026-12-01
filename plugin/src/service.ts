// The worker's whole job: run the engine on time or on demand, one scan at a time, and show it.
import type { OrcaWorkerApi } from 'orca/worker'
import type { Engine } from './engine'
import type { ScanMode, ScanReport, SettingsChange, WatchView } from './protocol'
import {
  checkHost,
  checkInterval,
  type Checked,
  DEFAULT_INTERVAL_MINUTES,
  isInterval,
  normalizeHost
} from './settings'
import { NO_HOST, statusBarItem, summary } from './status'

/** Holds the last scan of each host, newest first. */
const LAST_SCANS = 'lastScan'
const KEPT_HOSTS = 8
const STATUS_BAR_ITEM = 'last-scan'
/** Leaves Orca time to finish starting. */
const FIRST_DELAY_MS = 2_000
/** Below the 30 s Orca gives a command. */
const COMMAND_WAIT_MS = 20_000

type Settings = { host: string; intervalMinutes: number; botId: string }

export type Service = { stop(): Promise<void> }

export async function startService(orca: OrcaWorkerApi, engine: Engine): Promise<Service> {
  let settings = await readSettings(orca)
  let lastScans = asReports(await orca.storage.get(LAST_SCANS))
  let lastDryRun: ScanReport | null = null
  let running: { mode: ScanMode; done: Promise<ScanReport> } | null = null
  let timer: ReturnType<typeof setTimeout> | undefined
  let lastAttemptAt = lastScans[0]?.finishedAt ?? 0
  let nextScanAt: number | null = null
  let stopped = false

  const lastScanOf = (host: string): ScanReport | null =>
    lastScans.find((scan) => scan.host === host) ?? null

  const view = (): WatchView => ({
    running: running?.mode ?? null,
    nextScanAt,
    ...settings,
    lastScan: lastScanOf(settings.host),
    lastDryRun: lastDryRun?.host === settings.host ? lastDryRun : null
  })

  function show(): void {
    if (stopped) {
      return
    }
    const shown = view()
    orca.panels.post('watch.changed', shown)
    const item = statusBarItem(shown, Date.now())
    orca.host
      .call('statusBar.update', { id: STATUS_BAR_ITEM, ...item })
      .catch((error: unknown) => orca.log(`barre d'état : ${describe(error)}`))
  }

  /**
   * The next scan counts from the last attempt, so restarting the worker adds none. Without a host
   * there is nothing to plan.
   */
  function schedule(): void {
    clearTimeout(timer)
    nextScanAt = null
    if (stopped || !settings.host) {
      return
    }
    const interval = settings.intervalMinutes * 60_000
    // An attempt dated after now means the clock went back.
    const last = Math.min(lastAttemptAt, Date.now())
    const delay = Math.max(FIRST_DELAY_MS, last + interval - Date.now())
    nextScanAt = Date.now() + delay
    timer = setTimeout(() => void start('live'), delay)
    // Orca keeps the worker alive; a waiting scan alone should not.
    timer.unref()
  }

  /** Starts a scan, or joins the one that runs. */
  function start(mode: ScanMode): Promise<ScanReport> {
    if (!running) {
      clearTimeout(timer)
      nextScanAt = null
      running = { mode, done: scan(mode) }
      show()
    }
    return running.done
  }

  async function scan(mode: ScanMode): Promise<ScanReport> {
    const { host, botId } = settings
    let report: ScanReport
    try {
      report = await engine.scan({ host, botId, dryRun: mode === 'dryRun' })
    } catch (error) {
      report = failedReport(host, mode, describe(error))
    }
    running = null
    if (stopped) {
      return report
    }
    if (mode === 'dryRun') {
      lastDryRun = report
    } else {
      lastAttemptAt = Date.now()
      await record(report)
    }
    for (const error of report.errors) {
      orca.log(error)
    }
    schedule()
    show()
    return report
  }

  async function record(report: ScanReport): Promise<void> {
    if (report.status === 'busy') {
      return
    }
    // A failed scan could not count the alerts of its host that wait; they still do.
    const kept =
      report.status === 'failed'
        ? { ...report, pending: lastScanOf(report.host)?.pending ?? 0 }
        : report
    const others = lastScans.filter((scan) => scan.host !== report.host)
    lastScans = [kept, ...others].slice(0, KEPT_HOSTS)
    await orca.storage
      .set(LAST_SCANS, lastScans)
      .catch((error: unknown) => orca.log(`stockage : ${describe(error)}`))
  }

  async function command(mode: ScanMode): Promise<string> {
    if (!settings.host) {
      return `GitLab MR Watch : ${NO_HOST}`
    }
    if (running && running.mode !== mode) {
      return 'Un autre scan est en cours.'
    }
    let timeout: ReturnType<typeof setTimeout> | undefined
    const late = new Promise<null>((resolve) => {
      timeout = setTimeout(() => resolve(null), COMMAND_WAIT_MS)
    })
    const report = await Promise.race([start(mode), late])
    clearTimeout(timeout)
    return report ? `GitLab MR Watch : ${summary(report)}` : 'Le scan continue en arrière-plan.'
  }

  async function reloadSettings(): Promise<void> {
    const previous = settings
    settings = await readSettings(orca)
    const isPlanStale =
      settings.intervalMinutes !== previous.intervalMinutes || !settings.host !== !previous.host
    if (!running && isPlanStale) {
      schedule()
    }
    show()
  }

  /** Orca's settings hold the values, so Settings and the panel show the same ones. */
  async function saveSettings({ host, intervalMinutes }: SettingsChange): Promise<WatchView> {
    const changes: [key: string, value: string | number][] = []
    if (host !== undefined) {
      changes.push(['gitlabHost', accepted(checkHost(String(host)))])
    }
    if (intervalMinutes !== undefined) {
      changes.push(['intervalMinutes', accepted(checkInterval(String(intervalMinutes)))])
    }
    for (const [key, value] of changes) {
      await orca.settings.set(key, value)
    }
    await reloadSettings()
    return view()
  }

  orca.commands.register('scan-now', () => command('live'))
  orca.commands.register('dry-run', () => command('dryRun'))
  orca.panels.handle('watch.get', () => view())
  orca.panels.handle('watch.scan', ({ mode }) => {
    if (settings.host) {
      void start(mode)
    }
    return view()
  })
  orca.panels.handle('settings.save', saveSettings)
  orca.panels.handle('bots.list', async () => ({ bots: await engine.bots() }))
  orca.settings.onDidChange(() => {
    reloadSettings().catch((error: unknown) => orca.log(`réglages : ${describe(error)}`))
  })

  schedule()
  show()
  return {
    async stop() {
      stopped = true
      clearTimeout(timer)
      await engine.stop()
    }
  }
}

async function readSettings(orca: OrcaWorkerApi): Promise<Settings> {
  const { gitlabHost, intervalMinutes, botId } = await orca.settings.get()
  return {
    host: typeof gitlabHost === 'string' ? normalizeHost(gitlabHost) : '',
    intervalMinutes: isInterval(intervalMinutes) ? intervalMinutes : DEFAULT_INTERVAL_MINUTES,
    botId: typeof botId === 'string' ? botId : ''
  }
}

function failedReport(host: string, mode: ScanMode, error: string): ScanReport {
  return {
    status: 'failed',
    dryRun: mode === 'dryRun',
    host,
    finishedAt: Date.now(),
    user: null,
    baseline: false,
    authored: 0,
    reviews: 0,
    alerts: [],
    pending: 0,
    recipient: { state: 'notSelected' },
    errors: [error]
  }
}

function accepted<T>(checked: Checked<T>): T {
  if (checked.error !== null) {
    throw new Error(checked.error)
  }
  return checked.value
}

/** Version 0.2.0 saved a single report. */
function asReports(value: unknown): ScanReport[] {
  return (Array.isArray(value) ? value : [value]).filter(isReport)
}

function isReport(value: unknown): value is ScanReport {
  return (
    typeof value === 'object' &&
    value !== null &&
    'status' in value &&
    'finishedAt' in value &&
    'host' in value
  )
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}
