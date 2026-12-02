// `orca plugin check` renders the panel once per scenario. Requests are answered here, so no
// scenario reaches GitLab or Orca.
import { defineCheck, hostError } from 'orca/testing'
import { report, view } from './fixtures'
import type { Bot, WatchView } from './protocol'

const BOTS: Bot[] = [
  { id: 'id-alpha', name: 'Alpha', paused: false },
  { id: 'id-bravo', name: 'Bravo', paused: true }
]

function scenario(current: WatchView, bots: () => { bots: Bot[] } = () => ({ bots: BOTS })) {
  return {
    requests: {
      'watch.get': () => current,
      'watch.scan': () => current,
      'settings.save': () => current,
      'scope.save': () => current,
      'bots.list': bots
    }
  }
}

const alerts = [
  {
    reference: 'groupe/projet!12',
    url: 'https://gitlab.example/groupe/projet/-/merge_requests/12',
    headlines: ['2 nouveaux commentaires', 'pipeline 7 en échec'],
    delivery: 'pending' as const
  }
]

export default defineCheck({
  newInstallation: scenario(view({ host: '', lastScan: null })),
  noBot: scenario(view({ lastScan: null })),
  botSelected: scenario(
    view({
      botId: 'id-alpha',
      lastScan: report({ alerts: [{ ...alerts[0]!, delivery: 'sent' }] })
    })
  ),
  botMissing: scenario(
    view({ botId: 'id-old', lastScan: report({ status: 'partial', alerts, pending: 1 }) })
  ),
  botPaused: scenario(view({ botId: 'id-bravo' })),
  botListDown: scenario(view({ botId: 'id-alpha' }), () => {
    throw hostError('action_failed', 'orca ne répond pas')
  }),
  scanFailed: scenario(
    view({
      botId: 'id-alpha',
      lastScan: report({ status: 'failed', errors: ['glab : HTTP 401'] })
    })
  ),
  dryRun: scenario(
    view({
      botId: 'id-alpha',
      lastDryRun: report({
        dryRun: true,
        alerts: [
          {
            ...alerts[0]!,
            delivery: 'dryRun',
            message: {
              subject: 'GitLab projet 3 MR !12 : pipeline 7 en échec',
              body: 'Lien : https://gitlab.example'
            }
          }
        ]
      })
    })
  ),
  running: scenario(view({ botId: 'id-alpha', running: 'live' })),
  newHost: scenario(
    view({
      botId: 'id-alpha',
      host: 'gitlab.other.example:8443',
      intervalMinutes: 240,
      nextScanAt: Date.now() + 240 * 60_000,
      lastScan: null
    })
  ),
  invalidHost: scenario(view({ botId: 'id-alpha', host: 'https://gitlab.example' })),
  scopeAndAttention: scenario(
    view({
      botId: 'id-alpha',
      scope: {
        projects: [
          { path: 'groupe/projet', everyone: true, label: 'type::bug' },
          { path: 'groupe/autre', everyone: false }
        ],
        pins: ['ailleurs/depot!12'],
        excludeArchived: true
      },
      lastScan: report({
        followed: 4,
        attention: [
          {
            reference: 'ailleurs/depot!12',
            url: 'https://gitlab.example/ailleurs/depot/-/merge_requests/12',
            problems: ['conflit de fusion', '1 demande de changements']
          },
          { reference: 'projet 3 !4', url: null, problems: ['review attendue'] }
        ]
      })
    })
  ),
  attentionLastKnown: scenario(
    view({
      botId: 'id-alpha',
      lastScan: report({
        status: 'failed',
        errors: ['glab : HTTP 500'],
        attention: [
          {
            reference: 'groupe/projet!12',
            url: 'https://gitlab.example/groupe/projet/-/merge_requests/12',
            problems: ['discussions à résoudre avant la fusion'],
            stale: true
          }
        ],
        attentionTotal: 3,
        attentionAt: Date.now() - 15 * 60_000
      })
    })
  ),
  archivedIncluded: scenario(
    view({
      botId: 'id-alpha',
      scope: { projects: [], pins: [], excludeArchived: false }
    })
  )
})
