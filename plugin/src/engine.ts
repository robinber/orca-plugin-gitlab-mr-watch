// Runs the Rust engine. Arguments go straight to the process, never through a shell, and the
// engine stops by itself when its standard input closes, so it cannot outlive this worker.
import { spawn, type ChildProcess } from 'node:child_process'
import { chmodSync, existsSync, statSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import type { Bot, ScanReport } from './protocol'
import { isDefaultScope, type Scope } from './scope'

export type ScanOptions = { host: string; botId: string; dryRun: boolean; scope: Scope }

export type Engine = {
  scan(options: ScanOptions): Promise<ScanReport>
  bots(): Promise<Bot[]>
  /** Ends every running command. */
  stop(): Promise<void>
}

type Finished = { code: number | null; stdout: string; stderr: string }

const SCAN_TIMEOUT_MS = 5 * 60_000
const LIST_TIMEOUT_MS = 45_000
/** Orca kills a worker 2 s after asking it to stop. */
const STOP_GRACE_MS = 1_500
const MAX_OUTPUT_CHARS = 4 * 1024 * 1024
const EXIT_USAGE = 2

export const BUNDLED_ENGINE = fileURLToPath(new URL('../bin/gitlab-mr-watch', import.meta.url))

/** The `orca` command of the app that runs this worker, when it runs from an app bundle. */
export function ownOrcaCommand(execPath: string = process.execPath): string | null {
  const bundle = /^(.+?\.app\/Contents)\//.exec(execPath)?.[1]
  const command = bundle && `${bundle}/Resources/bin/orca`
  return command && existsSync(command) ? command : null
}

export function createEngine(binary: string, orcaCommand: string | null): Engine {
  const running = new Set<ChildProcess>()
  const orcaArgs = orcaCommand ? [`--orca=${orcaCommand}`] : []

  function run(args: string[], timeoutMs: number): Promise<Finished> {
    return new Promise((resolve, reject) => {
      if (!existsSync(binary)) {
        reject(new Error('moteur absent : lance scripts/build-plugin.sh'))
        return
      }
      const child = spawn(binary, args, { stdio: ['pipe', 'pipe', 'pipe'], shell: false })
      running.add(child)
      const timer = setTimeout(() => void end(child), timeoutMs)
      const finished: Finished = { code: null, stdout: '', stderr: '' }
      for (const stream of ['stdout', 'stderr'] as const) {
        child[stream].setEncoding('utf8').on('data', (text: string) => {
          finished[stream] = (finished[stream] + text).slice(0, MAX_OUTPUT_CHARS)
        })
      }
      // The engine may exit before its input closes; its exit code tells what happened.
      child.stdin.on('error', () => undefined)
      const settle = (act: () => void): void => {
        clearTimeout(timer)
        running.delete(child)
        act()
      }
      child.on('error', (error) => settle(() => reject(error)))
      child.on('close', (code) => settle(() => resolve({ ...finished, code })))
    })
  }

  /** Closes the input, then kills what did not stop in time. */
  function end(child: ChildProcess): Promise<void> {
    return new Promise((resolve) => {
      if (child.exitCode !== null || child.signalCode !== null) {
        resolve()
        return
      }
      const timer = setTimeout(() => child.kill('SIGKILL'), STOP_GRACE_MS)
      child.once('exit', () => {
        clearTimeout(timer)
        resolve()
      })
      child.stdin?.end()
    })
  }

  return {
    async scan({ host, botId, dryRun, scope }) {
      const args = ['scan', `--host=${host}`, '--stop-with-stdin', ...orcaArgs]
      if (botId) {
        args.push(`--bot-id=${botId}`)
      }
      // Without one, the engine follows the user's own wherever they are, archived projects left
      // out.
      if (!isDefaultScope(scope)) {
        args.push(`--scope=${JSON.stringify(scope)}`)
      }
      if (dryRun) {
        args.push('--dry-run')
      }
      const finished = await run(args, SCAN_TIMEOUT_MS)
      const report = finished.code === EXIT_USAGE ? null : parse(finished.stdout)
      if (!isScanReport(report)) {
        throw new Error(failure(finished))
      }
      return report
    },
    async bots() {
      const finished = await run(['bots', ...orcaArgs], LIST_TIMEOUT_MS)
      const list = finished.code === 0 ? parse(finished.stdout) : null
      if (!isBotList(list)) {
        throw new Error(failure(finished))
      }
      return list.bots
    },
    async stop() {
      await Promise.all([...running].map(end))
    }
  }
}

/** Some ways of copying a plugin folder lose the executable bit. */
export function makeExecutable(binary: string): void {
  if (existsSync(binary) && (statSync(binary).mode & 0o100) === 0) {
    chmodSync(binary, 0o755)
  }
}

function failure({ code, stderr }: Finished): string {
  const reason = stderr.split('\n').find((line) => line.trim()) ?? `code de sortie ${code ?? '?'}`
  const text = reason.replace(/^(error|gitlab-mr-watch): /, '').slice(0, 500)
  return code === EXIT_USAGE ? `réglage refusé : ${text}` : text
}

function parse(text: string): unknown {
  try {
    return JSON.parse(text)
  } catch {
    return null
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null
}

const STATUSES: readonly unknown[] = ['ok', 'partial', 'failed', 'busy']
const NUMBERS = ['finishedAt', 'authored', 'reviews', 'followed', 'pending'] as const

/**
 * Whether a report the engine printed, or that this worker or an earlier one stored, holds what
 * the worker and the panel read of it.
 */
export function isScanReport(value: unknown): value is ScanReport {
  return (
    isRecord(value) &&
    STATUSES.includes(value['status']) &&
    typeof value['host'] === 'string' &&
    NUMBERS.every((key) => typeof value[key] === 'number') &&
    isListOf(value['alerts'], (alert) => Array.isArray(alert['headlines'])) &&
    isListOf(value['attention'], (item) => Array.isArray(item['problems'])) &&
    Array.isArray(value['errors']) &&
    value['errors'].every((error) => typeof error === 'string') &&
    isRecord(value['recipient'])
  )
}

function isListOf(value: unknown, isItem: (item: Record<string, unknown>) => boolean): boolean {
  return Array.isArray(value) && value.every((item) => isRecord(item) && isItem(item))
}

function isBotList(value: unknown): value is { bots: Bot[] } {
  return isRecord(value) && Array.isArray(value['bots'])
}
