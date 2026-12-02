// The projects and pinned merge requests followed on the host in use, and whether archived
// projects are left out; each change saved at once.
import {
  atom,
  Button,
  Callout,
  Card,
  Field,
  IconButton,
  Input,
  plugin,
  read,
  Row,
  set,
  Stack,
  Switch,
  Text
} from 'orca'
import type { WatchView } from './protocol'
import {
  addPin,
  addProject,
  checkLabel,
  checkPin,
  checkProjectPath,
  describeScope,
  excludeArchived,
  type FollowedProject,
  removePin,
  removeProject,
  type Scope
} from './scope'
import type { Checked } from './settings'

type OnSaved = (view: WatchView) => void

const projectDraft = atom('')
const everyoneDraft = atom(false)
const labelDraft = atom('')
const pinDraft = atom('')
/** The mistake of the last attempt, on the field it concerns. */
const mistake = atom<{ field: 'project' | 'label' | 'pin'; text: string } | null>(null)
const saving = atom(false)
const refusal = atom<string | null>(null)

async function save(view: WatchView, scope: Checked<Scope>, onSaved: OnSaved): Promise<boolean> {
  if (scope.error !== null || read(saving)) {
    return false
  }
  set(saving, true)
  set(refusal, null)
  try {
    onSaved(await plugin.request('scope.save', { host: view.host, scope: scope.value }))
    return true
  } catch (error) {
    set(refusal, error instanceof Error ? error.message : String(error))
    return false
  } finally {
    set(saving, false)
  }
}

async function followProject(view: WatchView, onSaved: OnSaved): Promise<void> {
  const path = checkProjectPath(read(projectDraft), view.host)
  if (path.error !== null) {
    set(mistake, { field: 'project', text: path.error })
    return
  }
  const everyone = read(everyoneDraft)
  let project: FollowedProject = { path: path.value, everyone }
  const typed = read(labelDraft).trim()
  if (everyone && typed !== '') {
    const label = checkLabel(typed)
    if (label.error !== null) {
      set(mistake, { field: 'label', text: label.error })
      return
    }
    project = { ...project, label: label.value }
  }
  const scope = addProject(view.scope, project)
  if (scope.error !== null) {
    set(mistake, { field: 'project', text: scope.error })
    return
  }
  set(mistake, null)
  if (await save(view, scope, onSaved)) {
    set(projectDraft, '')
    set(everyoneDraft, false)
    set(labelDraft, '')
  }
}

async function pin(view: WatchView, onSaved: OnSaved): Promise<void> {
  const checked = checkPin(read(pinDraft), view.host)
  if (checked.error !== null) {
    set(mistake, { field: 'pin', text: checked.error })
    return
  }
  const scope = addPin(view.scope, checked.value)
  if (scope.error !== null) {
    set(mistake, { field: 'pin', text: scope.error })
    return
  }
  set(mistake, null)
  if (await save(view, scope, onSaved)) {
    set(pinDraft, '')
  }
}

function type(draft: typeof projectDraft, text: string): void {
  set(draft, text)
  set(mistake, null)
}

function errorOn(field: 'project' | 'label' | 'pin'): { error?: string } {
  const shown = read(mistake)
  return shown?.field === field ? { error: shown.text } : {}
}

function describeProject({ everyone, label }: FollowedProject): string {
  if (!everyone) {
    return 'Tes MR et tes reviews'
  }
  return label ? `Toutes les MR avec le label ${label}` : 'Toutes les MR'
}

export function ScopeCard({ view, onSaved }: { view: WatchView; onSaved: OnSaved }) {
  const { scope } = view
  const isSaving = read(saving)
  const shownRefusal = read(refusal)
  const everyone = read(everyoneDraft)
  const followProjectNow = () => followProject(view, onSaved)
  const pinNow = () => pin(view, onSaved)
  return (
    <Card
      title="Périmètre suivi"
      description="Commentaires, demandes de review, approbations, demandes de changements, pipeline en échec, conflit confirmé par GitLab et fusion."
    >
      <Stack gap="sm">
        <Text muted size="sm">
          {`${describeScope(scope)} Ce qui existe déjà quand tu ajoutes un dépôt ou une MR est relevé sans alerte, au prochain scan.`}
        </Text>
        <Switch
          label="Exclure les dépôts archivés"
          checked={scope.excludeArchived}
          disabled={isSaving}
          onChange={(checked) =>
            save(view, { value: excludeArchived(scope, checked), error: null }, onSaved)
          }
        />
        <Text muted size="xs">
          Dépôts et MR épinglées restent enregistrés. Quand un dépôt redevient visible, son
          historique est relevé sans alerte et ses problèmes actuels réapparaissent sous « À
          traiter ».
        </Text>
        {scope.projects.map((project) => (
          <Row key={project.path} gap="sm" align="center" justify="between">
            <Stack gap="none">
              <Text weight="medium">{project.path}</Text>
              <Text muted size="xs">
                {describeProject(project)}
              </Text>
            </Stack>
            <IconButton
              icon="delete"
              label={`Ne plus suivre ${project.path}`}
              variant="ghost"
              size="sm"
              disabled={isSaving}
              onPress={() =>
                save(view, { value: removeProject(scope, project.path), error: null }, onSaved)
              }
            />
          </Row>
        ))}
        <Field
          label="Dépôt à suivre"
          description="groupe/projet, ou le lien d'une page du dépôt."
          {...errorOn('project')}
        >
          <Input
            label="Dépôt à suivre"
            labelHidden
            value={read(projectDraft)}
            placeholder="groupe/projet"
            maxLength={2048}
            invalid={read(mistake)?.field === 'project'}
            disabled={isSaving}
            onChange={(text) => type(projectDraft, text)}
            onSubmit={followProjectNow}
          />
        </Field>
        <Switch
          label="Toutes les MR du dépôt, pas seulement les tiennes"
          checked={everyone}
          disabled={isSaving}
          onChange={(checked) => set(everyoneDraft, checked)}
        />
        {everyone && (
          <Field
            label="Label (facultatif)"
            description="Ne suit que les MR qui portent ce label."
            {...errorOn('label')}
          >
            <Input
              label="Label (facultatif)"
              labelHidden
              value={read(labelDraft)}
              maxLength={300}
              invalid={read(mistake)?.field === 'label'}
              disabled={isSaving}
              onChange={(text) => type(labelDraft, text)}
              onSubmit={followProjectNow}
            />
          </Field>
        )}
        <Row gap="sm">
          <Button
            size="sm"
            icon="add"
            disabled={isSaving || read(projectDraft).trim() === ''}
            onPress={followProjectNow}
          >
            Suivre le dépôt
          </Button>
        </Row>
        {scope.pins.map((pinned) => (
          <Row key={pinned} gap="sm" align="center" justify="between">
            <Text weight="medium">{pinned}</Text>
            <IconButton
              icon="delete"
              label={`Désépingler ${pinned}`}
              variant="ghost"
              size="sm"
              disabled={isSaving}
              onPress={() => save(view, { value: removePin(scope, pinned), error: null }, onSaved)}
            />
          </Row>
        ))}
        <Field
          label="MR à épingler"
          description="Son lien, ou groupe/projet!12. Elle est suivie même hors des dépôts ci-dessus."
          {...errorOn('pin')}
        >
          <Input
            label="MR à épingler"
            labelHidden
            value={read(pinDraft)}
            placeholder={`https://${view.host}/groupe/projet/-/merge_requests/12`}
            maxLength={2048}
            invalid={read(mistake)?.field === 'pin'}
            disabled={isSaving}
            onChange={(text) => type(pinDraft, text)}
            onSubmit={pinNow}
          />
        </Field>
        <Row gap="sm">
          <Button
            size="sm"
            icon="add"
            disabled={isSaving || read(pinDraft).trim() === ''}
            onPress={pinNow}
          >
            Épingler
          </Button>
        </Row>
        {shownRefusal && (
          <Callout tone="danger" title="Périmètre non enregistré">
            {shownRefusal}
          </Callout>
        )}
      </Stack>
    </Card>
  )
}
