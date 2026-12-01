// The rules of the settings the panel edits. Orca also enforces the manifest's bounds, and the
// engine reads hosts the same way (`Host` in src/domain.rs).
export const MIN_INTERVAL_MINUTES = 1
export const MAX_INTERVAL_MINUTES = 240
export const DEFAULT_INTERVAL_MINUTES = 5

export const MAX_HOST_LENGTH = 260
const MAX_HOST_NAME_LENGTH = 253
const MAX_PORT = 65_535
const LABEL = '[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?'
const HOST = new RegExp(`^(${LABEL}(?:\\.${LABEL})*)(?::([0-9]+))?$`)

export type Checked<T> = { value: T; error: null } | { value: null; error: string }

export function checkHost(text: string): Checked<string> {
  const typed = text.trim()
  const [, name, port] = HOST.exec(typed) ?? []
  const isValid =
    name !== undefined &&
    name.length <= MAX_HOST_NAME_LENGTH &&
    typed.length <= MAX_HOST_LENGTH &&
    (port === undefined || (Number(port) >= 1 && Number(port) <= MAX_PORT))
  return isValid
    ? { value: normalizeHost(typed), error: null }
    : {
        value: null,
        error: "Indique un nom d'hôte seul, sans https:// ni chemin, par exemple gitlab.example.com."
      }
}

export function checkInterval(text: string): Checked<number> {
  const typed = text.trim()
  const minutes = /^[0-9]+$/.test(typed) ? Number(typed) : null
  return isInterval(minutes)
    ? { value: minutes, error: null }
    : {
        value: null,
        error: `Indique un nombre entier de minutes, de ${MIN_INTERVAL_MINUTES} à ${MAX_INTERVAL_MINUTES}.`
      }
}

export function isInterval(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isInteger(value) &&
    value >= MIN_INTERVAL_MINUTES &&
    value <= MAX_INTERVAL_MINUTES
  )
}

/** As the engine names the host in its reports. */
export function normalizeHost(text: string): string {
  return text.trim().toLowerCase()
}
