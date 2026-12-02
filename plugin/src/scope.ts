// What the person follows on one host: projects, merge requests pinned one by one, and whether
// archived projects are left out. The engine checks the same rules again (src/scope.rs, and
// `ProjectPath`, `Pin` and `Label` in src/domain.rs), so a scope it would refuse is refused here
// first, with a reason to show.
import { type Checked, normalizeHost } from './settings'

export const MAX_PROJECTS = 50
export const MAX_PINS = 100
const MAX_PATH_LENGTH = 1024
const MAX_LABEL_LENGTH = 255
/** Beyond it, a number loses digits in JavaScript; no merge request comes near. */
const MAX_IID_DIGITS = 15

export type FollowedProject = {
  path: string
  /** The merge requests of everyone, not only the user's own and those they review. */
  everyone: boolean
  /** Narrows those of everyone to one label. */
  label?: string
}

export type Scope = {
  projects: FollowedProject[]
  pins: string[]
  /** Leaves out the merge requests of archived projects. Missing from the scopes saved before
   *  0.6.0, which leave them out too. */
  excludeArchived: boolean
}

/** What the engine follows without a scope: the user's own merge requests and review requests
 *  wherever they are, archived projects left out. */
export const DEFAULT_SCOPE: Scope = { projects: [], pins: [], excludeArchived: true }

export function isDefaultScope(scope: Scope): boolean {
  return scope.projects.length === 0 && scope.pins.length === 0 && scope.excludeArchived
}

const PROJECT_HELP = 'Indique un dépôt comme groupe/projet, ou colle son lien GitLab.'
const PIN_HELP =
  "Colle le lien d'une merge request, par exemple https://gitlab.example.com/groupe/projet/-/merge_requests/12, ou écris groupe/projet!12."
const LABEL_HELP = 'Un label a de 1 à 255 caractères, sans virgule ni retour à la ligne.'

function isSegment(segment: string): boolean {
  return (
    !segment.startsWith('-') && /[A-Za-z0-9]/.test(segment) && /^[A-Za-z0-9_.-]+$/.test(segment)
  )
}

export function isProjectPath(text: string): boolean {
  return text.length <= MAX_PATH_LENGTH && text.includes('/') && text.split('/').every(isSegment)
}

/** The path of an address on `host`, or of plain text; null when the address is elsewhere. */
function pathOf(text: string, host: string): { path: string } | { error: string } {
  const address = /^(https?):\/\/([^/?#]*)([^?#]*)/i.exec(text)
  if (!address) {
    return { path: text }
  }
  const [, scheme = '', authority = '', path = ''] = address
  const defaultPort = scheme.toLowerCase() === 'https' ? ':443' : ':80'
  const bare = (name: string) => {
    const lower = normalizeHost(name)
    return lower.endsWith(defaultPort) ? lower.slice(0, -defaultPort.length) : lower
  }
  if (!host || authority.includes('@') || bare(authority) !== bare(host)) {
    return { error: `Ce lien n'est pas sur ${host || "l'hôte GitLab réglé"}.` }
  }
  return { path: path.replace(/^\/+/, '') }
}

/** A project path, typed or taken from any page of the project on `host`. */
export function checkProjectPath(text: string, host: string): Checked<string> {
  const found = pathOf(text.trim(), host)
  if ('error' in found) {
    return { value: null, error: found.error }
  }
  const path = found.path
    .split('/-/')[0]!
    .replace(/\/+$/, '')
    .replace(/\.git$/, '')
  return isProjectPath(path) ? { value: path, error: null } : { value: null, error: PROJECT_HELP }
}

/** `group/project!12`, typed or taken from a link to the merge request on `host`. */
export function checkPin(text: string, host: string): Checked<string> {
  const found = pathOf(text.trim(), host)
  if ('error' in found) {
    return { value: null, error: found.error }
  }
  const [, path = '', iid = ''] =
    /^(.+?)\/-\/merge_requests\/([0-9]+)(?:\/.*)?$/.exec(found.path) ??
    /^(.+)!([0-9]+)$/.exec(found.path) ??
    []
  const number = iid.length <= MAX_IID_DIGITS ? Number(iid) : 0
  return isProjectPath(path) && number > 0
    ? { value: `${path}!${number}`, error: null }
    : { value: null, error: PIN_HELP }
}

export function checkLabel(text: string): Checked<string> {
  const label = text.trim()
  const isValid =
    [...label].length >= 1 &&
    [...label].length <= MAX_LABEL_LENGTH &&
    !label.includes(',') &&
    !/\p{Cc}/u.test(label)
  return isValid ? { value: label, error: null } : { value: null, error: LABEL_HELP }
}

const same = (a: string, b: string) => a.toLowerCase() === b.toLowerCase()

export function addProject(scope: Scope, project: FollowedProject): Checked<Scope> {
  if (scope.projects.some((known) => same(known.path, project.path))) {
    return { value: null, error: `${project.path} est déjà suivi.` }
  }
  if (scope.projects.length >= MAX_PROJECTS) {
    return { value: null, error: `Au plus ${MAX_PROJECTS} dépôts.` }
  }
  return { value: { ...scope, projects: [...scope.projects, project] }, error: null }
}

export function addPin(scope: Scope, pin: string): Checked<Scope> {
  if (scope.pins.some((known) => same(known, pin))) {
    return { value: null, error: `${pin} est déjà épinglée.` }
  }
  if (scope.pins.length >= MAX_PINS) {
    return { value: null, error: `Au plus ${MAX_PINS} merge requests épinglées.` }
  }
  return { value: { ...scope, pins: [...scope.pins, pin] }, error: null }
}

export function removeProject(scope: Scope, path: string): Scope {
  return { ...scope, projects: scope.projects.filter((project) => project.path !== path) }
}

export function removePin(scope: Scope, pin: string): Scope {
  return { ...scope, pins: scope.pins.filter((known) => known !== pin) }
}

/** Projects and pins stay saved either way. */
export function excludeArchived(scope: Scope, excluded: boolean): Scope {
  return { ...scope, excludeArchived: excluded }
}

/** A whole scope from the panel or from storage, rebuilt from the fields it may hold. */
export function checkScope(value: unknown): Checked<Scope> {
  const refused = (error: string): Checked<Scope> => ({ value: null, error })
  if (!isRecord(value) || !Array.isArray(value['projects']) || !Array.isArray(value['pins'])) {
    return refused('Périmètre illisible.')
  }
  // Saved before 0.6.0 without it: archived projects are left out all the same.
  const excluded = 'excludeArchived' in value ? value['excludeArchived'] : true
  if (typeof excluded !== 'boolean') {
    return refused('Périmètre illisible.')
  }
  let scope: Scope = excludeArchived(DEFAULT_SCOPE, excluded)
  for (const project of value['projects'] as unknown[]) {
    if (
      !isRecord(project) ||
      typeof project['path'] !== 'string' ||
      !isProjectPath(project['path'])
    ) {
      return refused(PROJECT_HELP)
    }
    const everyone = project['everyone'] === true
    const label = project['label']
    let followed: FollowedProject = { path: project['path'], everyone }
    if (label !== undefined) {
      if (typeof label !== 'string' || !everyone || checkLabel(label).value !== label) {
        return refused(LABEL_HELP)
      }
      followed = { ...followed, label }
    }
    const added = addProject(scope, followed)
    if (added.error !== null) {
      return added
    }
    scope = added.value
  }
  for (const pin of value['pins'] as unknown[]) {
    if (typeof pin !== 'string' || checkPin(pin, '').value !== pin) {
      return refused(PIN_HELP)
    }
    const added = addPin(scope, pin)
    if (added.error !== null) {
      return added
    }
    scope = added.value
  }
  return { value: scope, error: null }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
}

/** What following `scope` means, in the panel's words. */
export function describeScope(scope: Scope): string {
  const personal =
    scope.projects.length === 0
      ? "Tes merge requests et les reviews qu'on te demande sont suivies dans tous les dépôts."
      : "Tes merge requests et les reviews qu'on te demande ne sont suivies que dans les dépôts ci-dessous ; « Toutes les MR » y ajoute celles des autres."
  const archived = scope.excludeArchived
    ? 'Les MR des dépôts archivés ne sont ni affichées ni signalées.'
    : 'Les MR des dépôts archivés sont suivies comme les autres.'
  return `${personal} Les merge requests épinglées s'y ajoutent, où qu'elles soient. ${archived}`
}
