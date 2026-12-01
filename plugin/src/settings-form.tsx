// The GitLab host and the scan interval, edited together and saved on demand.
import { atom, Button, Callout, Field, Input, plugin, read, Row, set, Stack } from 'orca'
import type { WatchView } from './protocol'
import {
  checkHost,
  checkInterval,
  type Checked,
  MAX_HOST_LENGTH,
  MAX_INTERVAL_MINUTES,
  MIN_INTERVAL_MINUTES
} from './settings'
import { nextScan } from './status'

type OnSaved = (view: WatchView) => void

/** What the person typed; null shows the setting in use. */
const hostDraft = atom<string | null>(null)
const intervalDraft = atom<string | null>(null)
/** Set by a save that found a mistake, so nobody is corrected in the middle of a word. */
const checking = atom(false)
const saving = atom(false)
const outcome = atom<{ saved: boolean; text: string } | null>(null)

type Edited<T> = Checked<T> & { text: string; isChanged: boolean }

function edited<T>(draft: string | null, inUse: T, check: (text: string) => Checked<T>): Edited<T> {
  const text = draft ?? String(inUse)
  const checked = check(text)
  return { ...checked, text, isChanged: draft !== null && checked.value !== inUse }
}

function editedHost(view: WatchView): Edited<string> {
  return edited(read(hostDraft), view.host, checkHost)
}

function editedInterval(view: WatchView): Edited<number> {
  return edited(read(intervalDraft), view.intervalMinutes, checkInterval)
}

function type(draft: typeof hostDraft, text: string): void {
  set(draft, text)
  set(outcome, null)
}

function discard(): void {
  set(hostDraft, null)
  set(intervalDraft, null)
  set(checking, false)
  set(outcome, null)
}

async function save(view: WatchView, onSaved: OnSaved): Promise<void> {
  const host = editedHost(view)
  const interval = editedInterval(view)
  if (read(saving) || !(host.isChanged || interval.isChanged)) {
    return
  }
  if ((host.isChanged && host.error !== null) || (interval.isChanged && interval.error !== null)) {
    set(checking, true)
    return
  }
  set(saving, true)
  set(outcome, null)
  try {
    const saved = await plugin.request('settings.save', {
      ...(host.isChanged && host.value !== null ? { host: host.value } : {}),
      ...(interval.isChanged && interval.value !== null ? { intervalMinutes: interval.value } : {})
    })
    discard()
    onSaved(saved)
    set(outcome, { saved: true, text: confirmation(view, saved) })
  } catch (error) {
    const text = error instanceof Error ? error.message : String(error)
    set(outcome, { saved: false, text })
  } finally {
    set(saving, false)
  }
}

function confirmation(before: WatchView, after: WatchView): string {
  if (!after.host) {
    return "Aucun scan tant que l'hôte GitLab n'est pas indiqué."
  }
  const planned = `Prochain scan ${nextScan(after, Date.now())}, sur ${after.host}, puis toutes les ${after.intervalMinutes} min.`
  const waiting = before.lastScan?.pending ?? 0
  return before.host !== after.host && waiting > 0
    ? `${planned} Les alertes en attente sur ${before.host} (${waiting}) y restent jusqu'à ce que tu y reviennes.`
    : planned
}

export function SettingsForm({ view, onSaved }: { view: WatchView; onSaved: OnSaved }) {
  const host = editedHost(view)
  const interval = editedInterval(view)
  const isChanged = host.isChanged || interval.isChanged
  const isSaving = read(saving)
  const isChecking = read(checking)
  // A host saved elsewhere may be refused as it is; one not set yet is no mistake.
  const isRefusedAsSaved = !host.isChanged && view.host !== ''
  const hostError = isChecking || isRefusedAsSaved ? host.error : null
  const intervalError = isChecking ? interval.error : null
  const submit = () => save(view, onSaved)
  return (
    <Stack gap="sm">
      {!view.host && (
        <Callout tone="warning" title="Hôte GitLab à indiquer">
          Saisis ci-dessous le nom d'hôte auquel glab est connecté, par exemple gitlab.example.com.
          Rien n'est lu avant.
        </Callout>
      )}
      <Field
        label="Hôte GitLab"
        description="Nom d'hôte auquel glab est connecté, sans https://. Chaque hôte garde son propre suivi."
        {...(hostError === null ? {} : { error: hostError })}
      >
        <Input
          label="Hôte GitLab"
          labelHidden
          value={host.text}
          placeholder="gitlab.example.com"
          maxLength={MAX_HOST_LENGTH}
          invalid={hostError !== null}
          disabled={isSaving}
          onChange={(text) => type(hostDraft, text)}
          onSubmit={submit}
        />
      </Field>
      <Field
        label="Intervalle de scan (minutes)"
        description={`De ${MIN_INTERVAL_MINUTES} à ${MAX_INTERVAL_MINUTES}.`}
        {...(intervalError === null ? {} : { error: intervalError })}
      >
        <Input
          label="Intervalle de scan (minutes)"
          labelHidden
          value={interval.text}
          maxLength={10}
          invalid={intervalError !== null}
          disabled={isSaving}
          onChange={(text) => type(intervalDraft, text)}
          onSubmit={submit}
        />
      </Field>
      <Row gap="sm" wrap>
        <Button size="sm" icon="check" disabled={!isChanged || isSaving} onPress={submit}>
          {isSaving ? 'Enregistrement…' : 'Enregistrer'}
        </Button>
        {isChanged && !isSaving && (
          <Button size="sm" variant="ghost" onPress={discard}>
            Annuler
          </Button>
        )}
      </Row>
      <Outcome />
    </Stack>
  )
}

function Outcome() {
  const shown = read(outcome)
  if (!shown) {
    return null
  }
  return shown.saved ? (
    <Callout tone="success" title="Réglages enregistrés">
      {shown.text}
    </Callout>
  ) : (
    <Callout tone="danger" title="Enregistrement refusé, saisie conservée">
      {shown.text}
    </Callout>
  )
}
