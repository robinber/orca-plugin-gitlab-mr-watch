// Orca starts this worker with the plugin and stops it when the plugin is turned off.
import type { OrcaWorkerApi } from 'orca/worker'
import { BUNDLED_ENGINE, createEngine, makeExecutable, ownOrcaCommand } from './engine'
import { startService, type Service } from './service'

let service: Service | null = null

export default async function activate(orca: OrcaWorkerApi): Promise<void> {
  try {
    makeExecutable(BUNDLED_ENGINE)
  } catch (error) {
    // The scan that cannot start the engine will say so in the panel.
    orca.log(`moteur non exécutable : ${String(error)}`)
  }
  service = await startService(orca, createEngine(BUNDLED_ENGINE, ownOrcaCommand()))
}

export async function deactivate(): Promise<void> {
  await service?.stop()
}
