import { assert, test } from 'orca/testing'
import { spawnSync } from 'node:child_process'
import { existsSync } from 'node:fs'
import { BUNDLED_ENGINE } from './engine'
import {
  addPin,
  addProject,
  checkLabel,
  checkPin,
  checkProjectPath,
  checkScope,
  describeScope,
  DEFAULT_SCOPE,
  excludeArchived,
  isDefaultScope,
  MAX_PINS,
  MAX_PROJECTS,
  removePin,
  removeProject,
  type Scope
} from './scope'

const HOST = 'gitlab.example'

test('a project is named by its path or by any page of it on the host', () => {
  for (const [typed, path] of [
    ['groupe/projet', 'groupe/projet'],
    ['  groupe/sous-groupe/projet.x  ', 'groupe/sous-groupe/projet.x'],
    ['https://gitlab.example/groupe/projet', 'groupe/projet'],
    ['https://GitLab.Example:443/groupe/projet/', 'groupe/projet'],
    ['https://gitlab.example/groupe/projet.git', 'groupe/projet'],
    ['https://gitlab.example/groupe/projet/-/merge_requests?state=opened', 'groupe/projet'],
    ['https://gitlab.example/groupe/projet/-/tree/main#readme', 'groupe/projet'],
    ['http://gitlab.example:80/g/p', 'g/p']
  ]) {
    assert.deepEqual(checkProjectPath(typed!, HOST), { value: path, error: null }, typed)
  }
  for (const typed of [
    '',
    'projet',
    '/groupe/projet',
    'groupe//projet',
    'groupe/-projet',
    'groupe/projet!3',
    'groupe/pro jet',
    'groupe/é',
    'https://gitlab.example/projet',
    'ftp://gitlab.example/g/p'
  ]) {
    assert.match(checkProjectPath(typed, HOST).error ?? '', /groupe\/projet/, typed)
  }
  for (const typed of [
    'https://gitlab.other.example/g/p',
    'https://gitlab.example:8443/g/p',
    'https://me@gitlab.example/g/p',
    'https://gitlab.example.evil.example/g/p'
  ]) {
    assert.match(checkProjectPath(typed, HOST).error ?? '', /pas sur gitlab\.example/, typed)
  }
  assert.equal(
    checkProjectPath('https://gitlab.example:8443/g/p', 'gitlab.example:8443').value,
    'g/p'
  )
})

test('a merge request is pinned by its link on the host or as group/project!number', () => {
  for (const [typed, pin] of [
    ['g/p!12', 'g/p!12'],
    ['g/sub/p!007', 'g/sub/p!7'],
    ['https://gitlab.example/g/p/-/merge_requests/12', 'g/p!12'],
    ['https://gitlab.example/g/p/-/merge_requests/12/diffs?commit_id=a#note_3', 'g/p!12'],
    ['https://gitlab.example/g/p/-/merge_requests/12/', 'g/p!12']
  ]) {
    assert.deepEqual(checkPin(typed!, HOST), { value: pin, error: null }, typed)
  }
  for (const typed of [
    '',
    'g/p',
    'g/p!0',
    'g/p!-1',
    'g/p!1.5',
    'p!3',
    'g/p!1234567890123456',
    'https://gitlab.example/g/p/-/issues/12',
    'https://gitlab.example/g/p/-/merge_requests/new',
    'https://gitlab.example/g/p/merge_requests/12'
  ]) {
    assert.match(checkPin(typed, HOST).error ?? '', /lien d'une merge request/, typed)
  }
  assert.match(
    checkPin('https://gitlab.other.example/g/p/-/merge_requests/12', HOST).error ?? '',
    /pas sur gitlab\.example/
  )
})

test('a label is one name, trimmed, without comma nor control character', () => {
  assert.deepEqual(checkLabel('  type::bug & co  '), { value: 'type::bug & co', error: null })
  assert.equal(checkLabel('é'.repeat(255)).value, 'é'.repeat(255))
  for (const text of ['', '   ', 'a,b', 'a\nb', 'a\u0085b', 'x'.repeat(256)]) {
    assert.match(checkLabel(text).error ?? '', /1 à 255 caractères/, JSON.stringify(text))
  }
})

test('the same project or pin is not followed twice, nor beyond the limits', () => {
  let scope: Scope = DEFAULT_SCOPE
  scope = addProject(scope, { path: 'g/p', everyone: false }).value ?? scope
  assert.match(addProject(scope, { path: 'G/P', everyone: true }).error ?? '', /déjà suivi/)
  scope = addPin(scope, 'g/p!1').value ?? scope
  assert.match(addPin(scope, 'G/p!1').error ?? '', /déjà épinglée/)
  assert.deepEqual(removePin(removeProject(scope, 'g/p'), 'g/p!1'), DEFAULT_SCOPE)

  const full: Scope = {
    projects: Array.from({ length: MAX_PROJECTS }, (_, index) => ({
      path: `g/p${index}`,
      everyone: false
    })),
    pins: Array.from({ length: MAX_PINS }, (_, index) => `g/p!${index + 1}`),
    excludeArchived: true
  }
  assert.equal(checkScope(full).error, null)
  assert.match(addProject(full, { path: 'g/q', everyone: false }).error ?? '', /Au plus 50/)
  assert.match(addPin(full, 'g/q!1').error ?? '', /Au plus 100/)
})

test('a whole scope keeps only the fields the engine reads', () => {
  const read = checkScope({
    projects: [{ path: 'g/p', everyone: true, label: 'bug', other: 1 }],
    pins: ['g/q!2'],
    extra: true
  })
  assert.deepEqual(read.value, {
    projects: [{ path: 'g/p', everyone: true, label: 'bug' }],
    pins: ['g/q!2'],
    excludeArchived: true
  })
  assert.deepEqual(checkScope({ projects: [], pins: [], excludeArchived: false }).value, {
    projects: [],
    pins: [],
    excludeArchived: false
  })
  for (const value of [
    null,
    [],
    'x',
    { projects: [] },
    { pins: [] },
    { projects: [{}], pins: [] },
    { projects: [], pins: [], excludeArchived: 'false' },
    { projects: [], pins: [], excludeArchived: null },
    { projects: [], pins: [], excludeArchived: 0 }
  ]) {
    assert.notEqual(checkScope(value).error, null, JSON.stringify(value))
  }
})

test('the scope says what it follows', () => {
  assert.match(describeScope(DEFAULT_SCOPE), /dans tous les dépôts/)
  assert.match(describeScope(DEFAULT_SCOPE), /archivés ne sont ni affichées ni signalées/)
  const named = { projects: [{ path: 'g/p', everyone: false }], pins: [], excludeArchived: false }
  assert.match(describeScope(named), /ne sont suivies que dans les dépôts ci-dessous/)
  assert.match(describeScope(named), /archivés sont suivies comme les autres/)
})

test('leaving out archived projects keeps projects and pins, and only its default is no scope', () => {
  const scope: Scope = { projects: [{ path: 'g/p', everyone: false }], pins: ['g/q!1'], excludeArchived: true }
  const included = excludeArchived(scope, false)
  assert.deepEqual(included, { ...scope, excludeArchived: false })
  assert.deepEqual(excludeArchived(included, true), scope)
  assert.equal(isDefaultScope(DEFAULT_SCOPE), true)
  assert.equal(isDefaultScope(excludeArchived(DEFAULT_SCOPE, false)), false)
  assert.equal(isDefaultScope(scope), false)
})

const ACCEPTED_SCOPES: Scope[] = [
  {
    projects: [{ path: 'g/sub/p.x', everyone: true, label: 'type::bug & co/é' }],
    pins: [],
    excludeArchived: true
  },
  { projects: [{ path: 'g/p', everyone: false }], pins: ['autre/depot!12'], excludeArchived: false },
  { projects: [], pins: ['g/p!1', 'g/p!2'], excludeArchived: true },
  { projects: [], pins: [], excludeArchived: false }
]
const REFUSED_SCOPES: unknown[] = [
  { projects: [], pins: [], excludeArchived: 'false' },
  { projects: [], pins: [], excludeArchived: null },
  { projects: [{ path: 'p', everyone: false }], pins: [] },
  { projects: [{ path: 'g/p', everyone: false, label: 'x' }], pins: [] },
  { projects: [{ path: 'g/p', everyone: true, label: 'a,b' }], pins: [] },
  {
    projects: [
      { path: 'g/p', everyone: false },
      { path: 'G/P', everyone: true }
    ],
    pins: []
  },
  { projects: [], pins: ['g/p!0'] },
  { projects: [], pins: ['g/p!1', 'G/p!1'] },
  { projects: [], pins: Array.from({ length: MAX_PINS + 1 }, (_, index) => `g/p!${index + 1}`) }
]

test('the built engine accepts and refuses the same scopes', () => {
  if (!existsSync(BUNDLED_ENGINE)) {
    console.log('skipped: run scripts/build-plugin.sh first')
    return
  }
  // Without glab the engine stops before reading anything, once it accepted the scope.
  const exitCode = (scope: unknown) =>
    spawnSync(BUNDLED_ENGINE, [
      'scan',
      `--host=${HOST}`,
      `--scope=${JSON.stringify(scope)}`,
      '--glab=/nonexistent',
      '--dry-run'
    ]).status
  for (const scope of ACCEPTED_SCOPES) {
    assert.equal(checkScope(scope).error, null, JSON.stringify(scope))
    assert.equal(exitCode(scope), 1, JSON.stringify(scope))
  }
  for (const scope of REFUSED_SCOPES) {
    assert.notEqual(checkScope(scope).error, null, JSON.stringify(scope))
    assert.equal(exitCode(scope), 2, JSON.stringify(scope))
  }
})
