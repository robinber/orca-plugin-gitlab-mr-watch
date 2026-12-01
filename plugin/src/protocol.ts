// What the engine prints, and the contract between the worker and the panel.

export type Bot = { id: string; name: string; paused: boolean }

export type Alert = {
  reference: string
  /** Null when GitLab did not give the expected address. */
  url: string | null
  headlines: string[]
  delivery: 'sent' | 'pending' | 'dryRun'
  message?: { subject: string; body: string }
}

export type Recipient =
  | { state: 'notSelected' }
  | { state: 'available' | 'paused'; id: string; name: string }
  | { state: 'missing' | 'unchecked'; id: string }

/** `ScanReport` of the engine (src/report.rs). */
export type ScanReport = {
  status: 'ok' | 'partial' | 'failed' | 'busy'
  dryRun: boolean
  host: string
  finishedAt: number
  user: string | null
  baseline: boolean
  authored: number
  reviews: number
  alerts: Alert[]
  pending: number
  recipient: Recipient
  errors: string[]
}

export type ScanMode = 'live' | 'dryRun'

export type WatchView = {
  running: ScanMode | null
  /** Null while a scan runs and while no host is set. */
  nextScanAt: number | null
  /** Empty until the person names one: nothing is read before. */
  host: string
  intervalMinutes: number
  botId: string
  /** The last scans of `host`; those of another host are kept but not shown. */
  lastScan: ScanReport | null
  lastDryRun: ScanReport | null
}

/** Only the settings to change. */
export type SettingsChange = { host?: string; intervalMinutes?: number }

declare module 'orca' {
  interface PluginRequests {
    'watch.get': { output: WatchView }
    /** Starts a scan unless one runs; `watch.changed` tells when it ends. */
    'watch.scan': { input: { mode: ScanMode }; output: WatchView }
    /** Saves native settings and plans the next scan with them; a refusal tells why. */
    'settings.save': { input: SettingsChange; output: WatchView }
    'bots.list': { output: { bots: Bot[] } }
  }
  interface PluginPanelEvents {
    'watch.changed': WatchView
  }
}
