// Shared by the tests and the panel scenarios.
import type { ScanReport, WatchView } from './protocol'

export const HOST = 'gitlab.example'

export function report(changes: Partial<ScanReport> = {}): ScanReport {
  return {
    status: 'ok',
    dryRun: false,
    host: HOST,
    finishedAt: Date.now(),
    user: 'moi',
    baseline: false,
    authored: 3,
    reviews: 1,
    alerts: [],
    pending: 0,
    recipient: { state: 'notSelected' },
    errors: [],
    ...changes
  }
}

export function view(changes: Partial<WatchView> = {}): WatchView {
  return {
    running: null,
    nextScanAt: null,
    host: HOST,
    intervalMinutes: 5,
    botId: '',
    lastScan: report(),
    lastDryRun: null,
    ...changes
  }
}
