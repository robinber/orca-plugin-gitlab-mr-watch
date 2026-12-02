import { afterEach, assert, test } from 'orca/testing'
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createEngine, makeExecutable, ownOrcaCommand } from './engine'
import { report } from './fixtures'
import { DEFAULT_SCOPE } from './scope'

const folders: string[] = []
afterEach(() => {
  for (const folder of folders.splice(0)) {
    rmSync(folder, { recursive: true, force: true })
  }
})

function folder(): string {
  const path = mkdtempSync(join(tmpdir(), 'mr-watch-'))
  folders.push(path)
  return path
}

function script(body: string): string {
  const path = join(folder(), 'engine')
  writeFileSync(path, `#!/bin/sh\n${body}\n`)
  chmodSync(path, 0o755)
  return path
}

async function failureOf(work: Promise<unknown>): Promise<string> {
  try {
    await work
  } catch (error) {
    return error instanceof Error ? error.message : String(error)
  }
  throw new Error('expected a failure')
}

const scan = { host: 'gitlab.example', botId: '', dryRun: false, scope: DEFAULT_SCOPE }

test('passes each option as one argument, whatever it holds', async () => {
  const path = script(`printf '%s\\n' "$@" > "$(dirname "$0")/argv"
printf '%s' '${JSON.stringify(report())}'`)
  const engine = createEngine(path, '/x/orca')
  await engine.scan({
    host: 'h; touch pwned $(id)',
    botId: 'bot-a',
    dryRun: true,
    scope: DEFAULT_SCOPE
  })
  assert.deepEqual(readFileSync(join(path, '../argv'), 'utf8').trim().split('\n'), [
    'scan',
    '--host=h; touch pwned $(id)',
    '--stop-with-stdin',
    '--orca=/x/orca',
    '--bot-id=bot-a',
    '--dry-run'
  ])
})

test('passes a scope as one JSON argument, and none when it is the default', async () => {
  const path = script(`printf '%s\\n' "$@" > "$(dirname "$0")/argv"
printf '%s' '${JSON.stringify(report())}'`)
  const engine = createEngine(path, null)
  const argv = () => readFileSync(join(path, '../argv'), 'utf8').trim().split('\n')
  const scope = {
    projects: [{ path: 'g/p', everyone: true, label: "a'b $(id)" }],
    pins: ['g/q!3'],
    excludeArchived: true
  }
  await engine.scan({ ...scan, scope })
  assert.deepEqual(argv().slice(3), [`--scope=${JSON.stringify(scope)}`])
  await engine.scan(scan)
  assert.deepEqual(argv().length, 3)
  await engine.scan({ ...scan, scope: { ...DEFAULT_SCOPE, excludeArchived: false } })
  assert.deepEqual(argv().slice(3), [
    '--scope={"projects":[],"pins":[],"excludeArchived":false}'
  ])
})

test('a partial scan is a report, not a failure, unless the panel could not show it', async () => {
  const partial = report({ status: 'partial', errors: ['e'] })
  const engine = createEngine(script(`printf '%s' '${JSON.stringify(partial)}'; exit 3`), null)
  assert.equal((await engine.scan(scan)).status, 'partial')
  const { attention: _, ...unshown } = partial
  const old = createEngine(script(`printf '%s' '${JSON.stringify(unshown)}'; exit 3`), null)
  assert.equal(await failureOf(old.scan(scan)), 'code de sortie 3')
})

test('explains a missing engine, a refused setting and a crash', async () => {
  const missing = createEngine(join(folder(), 'absent'), null)
  assert.match(await failureOf(missing.scan(scan)), /moteur absent/)
  const usage = createEngine(script("echo 'error: bad host' >&2; exit 2"), null)
  assert.equal(await failureOf(usage.scan(scan)), 'réglage refusé : bad host')
  const crash = createEngine(script('exit 9'), null)
  assert.equal(await failureOf(crash.scan(scan)), 'code de sortie 9')
  const list = createEngine(script("echo 'gitlab-mr-watch: cannot list the bots' >&2; exit 1"), null)
  assert.equal(await failureOf(list.bots()), 'cannot list the bots')
})

test('stopping closes the input of a running scan, then kills what ignores it', async () => {
  for (const body of ['cat > /dev/null; exit 1', 'exec sleep 60']) {
    const path = script(`: > "$(dirname "$0")/started"\n${body}`)
    const engine = createEngine(path, null)
    const failed = failureOf(engine.scan(scan))
    while (!existsSync(join(path, '../started'))) {
      await new Promise((resolve) => setTimeout(resolve, 10))
    }
    const began = Date.now()
    await engine.stop()
    assert.ok(Date.now() - began < 1_900, 'before Orca kills the worker')
    await failed
  }
})

test('restores the executable bit and finds the CLI of the running app', () => {
  const path = script('exit 0')
  chmodSync(path, 0o644)
  makeExecutable(path)
  assert.equal(statSync(path).mode & 0o777, 0o755)
  assert.equal(ownOrcaCommand('/usr/bin/node'), null)
  assert.equal(ownOrcaCommand('/nowhere/Orca.app/Contents/MacOS/Orca'), null)
})
