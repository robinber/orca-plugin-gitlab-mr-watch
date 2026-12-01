import { assert, test } from 'orca/testing'
import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { BUNDLED_ENGINE } from './engine'
import {
  checkHost,
  checkInterval,
  DEFAULT_INTERVAL_MINUTES,
  isInterval,
  MAX_HOST_LENGTH,
  MAX_INTERVAL_MINUTES,
  MIN_INTERVAL_MINUTES
} from './settings'

const ACCEPTED_HOSTS = [
  'gitlab.com',
  'gitlab.sub.example.com',
  'localhost:8443',
  'localhost:65535',
  'a',
  'xn--bcher-kva.example',
  '192.0.2.7',
  `${'a'.repeat(63)}.example`
]
const REFUSED_HOSTS = [
  '-x',
  '--help',
  'https://gitlab.com',
  'gitlab.com/group',
  'gitlab.com.',
  'gitlab..com',
  '..',
  'gitlab.com:0',
  'gitlab.com:',
  'gitlab.com:+443',
  'gitlab.com:65536',
  'me@gitlab.example',
  'a b',
  'a_b',
  'é.fr',
  // The Kelvin sign becomes an ASCII k in lower case.
  'K.example',
  'a\nb',
  `${'a'.repeat(64)}.example`,
  `${'a.'.repeat(127)}a`
]

test('accepts host names with an optional port, in lower case and without outer spaces', () => {
  for (const host of ACCEPTED_HOSTS) {
    assert.deepEqual(checkHost(host), { value: host, error: null }, host)
  }
  assert.equal(checkHost('  GitLab.Example:8443 ').value, 'gitlab.example:8443')
})

test('refuses anything else as a host', () => {
  for (const host of ['', '  ', ...REFUSED_HOSTS]) {
    assert.match(checkHost(host).error ?? '', /nom d'hôte seul, sans https/, JSON.stringify(host))
  }
})

test('accepts whole minutes of the range only', () => {
  assert.equal(checkInterval(' 15 ').value, 15)
  for (const minutes of [MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES]) {
    assert.equal(checkInterval(String(minutes)).value, minutes)
    assert.ok(isInterval(minutes))
  }
  for (const text of ['', 'abc', '0', '241', '-5', '+5', '1.5', '1,5', '5 min', '1e2', '0x10']) {
    assert.match(checkInterval(text).error ?? '', /nombre entier de minutes, de 1 à 240/, text)
  }
  for (const value of [0, 241, 1.5, NaN, Infinity, '5', null]) {
    assert.equal(isInterval(value), false, String(value))
  }
})

test('the manifest declares the same bounds, and no host', () => {
  const manifest = JSON.parse(readFileSync(new URL('../orca-plugin.json', import.meta.url), 'utf8'))
  const declared = (key: string) =>
    manifest.contributes.settings.find((setting: { key: string }) => setting.key === key)
  const interval = declared('intervalMinutes')
  assert.equal(interval.minimum, MIN_INTERVAL_MINUTES)
  assert.equal(interval.maximum, MAX_INTERVAL_MINUTES)
  assert.equal(interval.default, DEFAULT_INTERVAL_MINUTES)
  assert.equal(declared('gitlabHost').maxLength, MAX_HOST_LENGTH)
  assert.equal(declared('gitlabHost').default, '')
  assert.equal(checkHost(declared('gitlabHost').placeholder).error, null)
})

test('the built engine accepts and refuses the same hosts', () => {
  if (!existsSync(BUNDLED_ENGINE)) {
    console.log('skipped: run scripts/build-plugin.sh first')
    return
  }
  // Without glab the engine stops before reading anything, once it accepted the host.
  const exitCode = (host: string) =>
    spawnSync(BUNDLED_ENGINE, ['scan', `--host=${host}`, '--glab=/nonexistent', '--dry-run']).status
  for (const host of ACCEPTED_HOSTS) {
    assert.equal(exitCode(host), 1, host)
  }
  for (const host of REFUSED_HOSTS) {
    assert.equal(exitCode(host), 2, JSON.stringify(host))
  }
})
