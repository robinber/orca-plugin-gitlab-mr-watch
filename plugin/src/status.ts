// How the status bar and commands describe the last scan.
import type { ScanMode, ScanReport, WatchView } from './protocol'

export type StatusBarItem = {
  text: string
  icon: 'branch' | 'refresh'
  tone: 'neutral' | 'warning' | 'danger'
  tooltip: string
}

/** What to do before the first scan of a new installation. */
export const NO_HOST = "indique d'abord l'hôte GitLab dans le panneau."

export function statusBarItem(
  { host, lastScan, running }: Pick<WatchView, 'host' | 'lastScan' | 'running'>,
  now: number
): StatusBarItem {
  if (running) {
    const tooltip = `GitLab MR Watch : ${running === 'live' ? 'scan' : 'scan à blanc'} en cours`
    return { text: 'MR …', icon: 'refresh', tone: 'neutral', tooltip }
  }
  if (!host) {
    const tooltip = `GitLab MR Watch : ${NO_HOST}`
    return { text: 'MR', icon: 'branch', tone: 'neutral', tooltip }
  }
  if (!lastScan) {
    const tooltip = 'GitLab MR Watch : aucun scan pour l\'instant'
    return { text: 'MR', icon: 'branch', tone: 'neutral', tooltip }
  }
  const waiting = lastScan.pending > 0 ? ` · ${lastScan.pending} en attente` : ''
  const tones = { ok: 'neutral', busy: 'neutral', partial: 'warning', failed: 'danger' } as const
  return {
    text: `MR ${clock(lastScan.finishedAt, now)}${waiting}`,
    icon: 'branch',
    tone: tones[lastScan.status],
    tooltip: `GitLab MR Watch, dernier scan ${clock(lastScan.finishedAt, now)} : ${summary(lastScan)} Cliquer pour scanner maintenant.`
  }
}

/** One or two sentences. */
export function summary(report: ScanReport): string {
  if (report.status === 'busy') {
    return 'un autre scan était en cours.'
  }
  if (report.status === 'failed') {
    return `échec. ${report.errors[0] ?? ''}`.trim()
  }
  const count = (delivery: string): number =>
    report.alerts.filter((alert) => alert.delivery === delivery).length
  const parts = [`${report.authored} MR`, `${report.reviews} à relire`]
  if ((report.followed ?? 0) > 0) {
    parts.push(plural(report.followed ?? 0, 'autre suivie', 'autres suivies'))
  }
  if (report.dryRun) {
    parts.push(plural(count('dryRun'), 'alerte à envoyer', 'alertes à envoyer'))
  } else {
    parts.push(plural(count('sent'), 'alerte envoyée', 'alertes envoyées'))
  }
  if (report.pending > 0 && !report.dryRun) {
    parts.push(`${report.pending} en attente`)
  }
  const notes = [
    report.baseline ? 'Premier relevé, sans alerte.' : '',
    report.errors.length > 0 ? `${plural(report.errors.length, 'erreur', 'erreurs')}.` : ''
  ]
  return [`${parts.join(', ')}.`, ...notes].filter(Boolean).join(' ')
}

function plural(count: number, one: string, many: string): string {
  return `${count} ${count > 1 ? many : one}`
}

export function nextScan({ host, nextScanAt }: WatchView, now: number): string {
  if (!host) {
    return "quand l'hôte GitLab sera indiqué"
  }
  return nextScanAt === null ? 'après le scan en cours' : `vers ${clock(nextScanAt, now)}`
}

/** The time, with the day when it is not today. */
export function clock(at: number, now: number): string {
  const day = (time: number): string =>
    new Date(time).toLocaleDateString('fr-FR', { day: '2-digit', month: '2-digit' })
  const time = new Date(at).toLocaleTimeString('fr-FR', { hour: '2-digit', minute: '2-digit' })
  return day(at) === day(now) ? time : `${day(at)} ${time}`
}
