// What the engine prints, and the contract between the worker and the panel.
import type { Scope } from './scope'

export type Bot = { id: string; name: string; paused: boolean }

export type Alert = {
  reference: string
  /** Null when GitLab did not give the expected address. */
  url: string | null
  headlines: string[]
  delivery: 'sent' | 'pending' | 'dryRun'
  message?: { subject: string; body: string }
}

/** A merge request with problems still there at the last scan, alerted once each. */
export type Attention = {
  reference: string
  url: string | null
  problems: string[]
  /** The scan could not read it again: its problems are the last ones known. Missing before
   *  0.5.0. */
  stale?: boolean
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
  /** Merge requests followed beside the user's own and reviews: of followed projects, pinned.
   *  Missing from the reports of version 0.4.0. */
  followed?: number
  alerts: Alert[]
  /** Missing from the reports of version 0.4.0. The user's own and reviews come first. */
  attention?: Attention[]
  /** How many merge requests need the person, listed or not. Missing before 0.5.0. */
  attentionTotal?: number
  /** Set by the worker when a failed scan keeps the list of an earlier one: when that one ended. */
  attentionAt?: number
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
  /** What is followed on `host`; by default the user's own merge requests and reviews,
   *  archived projects left out. */
  scope: Scope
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
    /** Replaces the scope of `host`, which must still be the host in use; the next scan reads it. */
    'scope.save': { input: { host: string; scope: Scope }; output: WatchView }
    'bots.list': { output: { bots: Bot[] } }
  }
  interface PluginPanelEvents {
    'watch.changed': WatchView
  }
}
