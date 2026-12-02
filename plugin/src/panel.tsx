import {
  atom,
  Button,
  Callout,
  Card,
  Code,
  Collapsible,
  Heading,
  KeyValue,
  List,
  ListItem,
  plugin,
  read,
  RelativeTime,
  Row,
  Select,
  set,
  settings,
  shell,
  Spinner,
  Stack,
  Text,
  type PanelContext
} from 'orca'
import type { Alert, Attention, Bot, ScanMode, ScanReport, WatchView } from './protocol'
import { ScopeCard } from './scope-form'
import { SettingsForm } from './settings-form'
import { nextScan, summary } from './status'

type Bots = { state: 'loading' } | { state: 'ready'; bots: Bot[] } | { state: 'failed'; reason: string }

const watch = atom<WatchView | null>(null)
const bots = atom<Bots>({ state: 'loading' })
const problem = atom<string | null>(null)

/** Runs each time the panel opens, so the menu always lists the bots of the moment. */
export function setup(ctx: PanelContext): void {
  ctx.subscriptions.push(plugin.on('watch.changed', (view) => set(watch, view)))
  void attempt(async () => set(watch, await plugin.request('watch.get')))
  void loadBots()
}

async function loadBots(): Promise<void> {
  set(bots, { state: 'loading' })
  try {
    const answer = await plugin.request('bots.list', undefined, { timeoutMs: 60_000 })
    set(bots, { state: 'ready', bots: answer.bots })
  } catch (error) {
    set(bots, { state: 'failed', reason: describe(error) })
  }
}

async function selectBot(id: string): Promise<void> {
  await attempt(() => settings.set('botId', id))
}

async function scan(mode: ScanMode): Promise<void> {
  await attempt(async () => set(watch, await plugin.request('watch.scan', { mode })))
}

async function attempt(act: () => Promise<void>): Promise<void> {
  try {
    await act()
    set(problem, null)
  } catch (error) {
    set(problem, describe(error))
  }
}

function describe(error: unknown): string {
  return error instanceof Error ? error.message : String(error)
}

export default function Panel() {
  const view = read(watch)
  const failure = read(problem)
  return (
    <Stack gap="md">
      <Heading>GitLab MR Watch</Heading>
      {failure && (
        <Callout tone="danger" title="Action impossible">
          {failure}
        </Callout>
      )}
      {view ? <Content view={view} /> : <Spinner label="Chargement" />}
    </Stack>
  )
}

function Content({ view }: { view: WatchView }) {
  const canScan = view.running === null && view.host !== ''
  return (
    <Stack gap="md">
      <Recipient botId={view.botId} pending={view.lastScan?.pending ?? 0} />
      <SettingsForm view={view} onSaved={(saved) => set(watch, saved)} />
      <Row gap="sm" wrap>
        <Button
          icon="refresh"
          disabled={!canScan}
          onPress={() => scan('live')}
        >
          Scanner maintenant
        </Button>
        <Button
          variant="outline"
          disabled={!canScan}
          tooltip="Montre les alertes sans rien envoyer ni enregistrer"
          onPress={() => scan('dryRun')}
        >
          Scan à blanc
        </Button>
      </Row>
      {view.running && (
        <Spinner label={view.running === 'live' ? 'Scan en cours' : 'Scan à blanc en cours'} />
      )}
      <LastScan view={view} />
      {view.lastScan && <ToHandle report={view.lastScan} />}
      {view.host !== '' && <ScopeCard view={view} onSaved={(saved) => set(watch, saved)} />}
      {view.lastDryRun && <DryRun report={view.lastDryRun} />}
    </Stack>
  )
}

function Recipient({ botId, pending }: { botId: string; pending: number }) {
  const list = read(bots)
  const known = list.state === 'ready' ? list.bots : []
  const selected = known.find((bot) => bot.id === botId)
  const options = known.map((bot) => ({
    value: bot.id,
    label: bot.paused ? `${bot.name} (en pause)` : bot.name
  }))
  // Keeps showing a selection the list does not hold.
  const orphan =
    botId && !selected
      ? [{ value: botId, label: `Bot ${botId.slice(0, 8)}…`, disabled: true }]
      : []
  return (
    <Stack gap="sm">
      <Row gap="sm" align="end" justify="between">
        <Select
          label="Bot destinataire"
          placeholder={list.state === 'loading' ? 'Chargement des bots…' : 'Choisir un bot'}
          value={botId}
          options={[...options, ...orphan]}
          disabled={list.state !== 'ready'}
          onChange={selectBot}
        />
        <Button variant="ghost" size="sm" disabled={list.state === 'loading'} onPress={loadBots}>
          Actualiser
        </Button>
      </Row>
      <RecipientNotice list={list} botId={botId} selected={selected} pending={pending} />
    </Stack>
  )
}

function RecipientNotice({
  list,
  botId,
  selected,
  pending
}: {
  list: Bots
  botId: string
  selected: Bot | undefined
  pending: number
}) {
  const kept =
    pending > 0
      ? `Les alertes attendent (${pending}) et partiront ensuite.`
      : 'Les alertes attendront jusque-là.'
  if (list.state === 'failed') {
    return (
      <Callout tone="danger" title="Liste des bots illisible">
        {`${list.reason}. Le choix enregistré est conservé.`}
      </Callout>
    )
  }
  if (list.state === 'loading') {
    return null
  }
  if (!botId) {
    const advice = list.bots.length > 0 ? 'Choisis un bot dans le menu.' : 'Crée un bot dans Orca.'
    return (
      <Callout tone="warning" title="Aucun bot choisi">
        {`${advice} ${kept}`}
      </Callout>
    )
  }
  if (!selected) {
    return (
      <Callout tone="danger" title="Bot indisponible">
        {`Le bot enregistré (${botId}) n'existe plus sur cet ordinateur. Choisis-en un autre. ${kept}`}
      </Callout>
    )
  }
  if (selected.paused) {
    return (
      <Callout tone="warning" title={`${selected.name} est en pause`}>
        {`Réactive-le dans Orca ou choisis un autre bot. ${kept}`}
      </Callout>
    )
  }
  return null
}

function LastScan({ view }: { view: WatchView }) {
  const report = view.lastScan
  return (
    <Card title="Dernier scan">
      <Stack gap="sm">
        {report ? (
          <Text>
            <RelativeTime at={report.finishedAt} /> : {summary(report)}
          </Text>
        ) : (
          <Text muted>
            Aucun scan de cet hôte pour l'instant. Le premier enregistre l'existant, sans alerte.
          </Text>
        )}
        {report && <Errors report={report} />}
        {report && <Alerts alerts={report.alerts} />}
        <KeyValue
          items={[
            { label: 'Compte', value: report?.user ?? 'inconnu' },
            { label: 'Prochain scan', value: nextScan(view, Date.now()) }
          ]}
        />
      </Stack>
    </Card>
  )
}

function DryRun({ report }: { report: ScanReport }) {
  return (
    <Card title="Scan à blanc" description="Rien n'a été envoyé ni enregistré.">
      <Stack gap="sm">
        <Text>
          <RelativeTime at={report.finishedAt} /> : {summary(report)}
        </Text>
        <Errors report={report} />
        {report.alerts.map((alert) => (
          <Collapsible key={alert.reference} title={alert.message?.subject ?? alert.reference}>
            <Code block>{alert.message?.body ?? ''}</Code>
          </Collapsible>
        ))}
      </Stack>
    </Card>
  )
}

function Errors({ report }: { report: ScanReport }) {
  if (report.errors.length === 0) {
    return null
  }
  const failed = report.status === 'failed'
  return (
    <Callout tone={failed ? 'danger' : 'warning'} title={failed ? 'Scan en échec' : 'Scan incomplet'}>
      <List>
        {report.errors.slice(0, 10).map((error) => (
          <ListItem key={error} description={error} />
        ))}
      </List>
      {!failed && (
        <Text muted size="xs">
          Rien n'est perdu : le prochain scan rattrape ce qui manque.
        </Text>
      )}
    </Callout>
  )
}

function Alerts({ alerts }: { alerts: Alert[] }) {
  if (alerts.length === 0) {
    return null
  }
  return (
    <List label="Alertes">
      {alerts.map((alert) => {
        const { url } = alert
        const state = alert.delivery === 'sent' ? 'envoyée' : 'en attente'
        return (
          <ListItem
            key={alert.reference}
            title={alert.reference}
            description={`${alert.headlines.join(', ')} — ${state}`}
            icon={alert.delivery === 'sent' ? 'check' : 'bell'}
            {...(url ? { onPress: () => shell.openExternal(url) } : {})}
          />
        )
      })}
    </List>
  )
}

/**
 * What still needs the person, alerted only when it appeared. What the last scan could not read
 * again is shown as last known rather than dropped, and what the list leaves out is counted.
 */
function ToHandle({ report }: { report: ScanReport }) {
  const attention = report.attention ?? []
  if (attention.length === 0) {
    return null
  }
  const hidden = Math.max(0, (report.attentionTotal ?? 0) - attention.length)
  const stale = attention.filter((item) => item.stale).length
  return (
    <Card
      title="À traiter"
      description="Encore vrai au dernier scan ; chaque problème n'est alerté qu'à son apparition."
    >
      <Stack gap="sm">
        {report.attentionAt !== undefined ? (
          <Callout tone="warning" title="Dernier état connu">
            <Text>
              Le dernier scan a échoué : voici la liste du dernier scan abouti,{' '}
              <RelativeTime at={report.attentionAt} />, à confirmer au prochain.
            </Text>
          </Callout>
        ) : (
          stale > 0 && (
            <Callout tone="warning" title="Liste incomplète">
              {stale > 1
                ? `${stale} MR n'ont pas pu être relues : leurs problèmes sont les derniers connus.`
                : "1 MR n'a pas pu être relue : ses problèmes sont les derniers connus."}
            </Callout>
          )
        )}
        <List>
          {attention.map((item) => (
            <AttentionItem key={item.reference} item={item} />
          ))}
        </List>
        {hidden > 0 && (
          <Text muted size="sm">
            {`Et ${plural(hidden, 'autre MR non listée', 'autres MR non listées')} ici : tes MR et tes reviews passent en premier.`}
          </Text>
        )}
      </Stack>
    </Card>
  )
}

function AttentionItem({ item }: { item: Attention }) {
  const { url } = item
  const problems = item.problems.join(', ')
  return (
    <ListItem
      title={item.reference}
      description={item.stale ? `${problems} — dernier état connu` : problems}
      icon={item.stale ? 'info' : 'warning'}
      {...(url ? { onPress: () => shell.openExternal(url) } : {})}
    />
  )
}

function plural(count: number, one: string, many: string): string {
  return `${count} ${count > 1 ? many : one}`
}
