/**
 * Studio's own Script Sync, as a script read or write reports it. The runtime
 * chunk answers `scriptSync` (`synced`, `errored` or `skipped`, from
 * InstanceFileSyncService); a result gives it as `persistence`, the field a
 * Rojo-linked place uses, so the caller reads one field either way.
 *
 * Script Sync needs nothing from Tessel: Studio saves an edit of a synced
 * script to its file, and applies an edit of the file to the script. A write
 * therefore stays the plain Studio write it is on a place with no Rojo link.
 */

export const SCRIPT_SYNC_SKIPPED_NOTE = "Studio's Script Sync syncs this script's folder but skips this script (it has attributes or tags, or a name a file cannot hold), so an edit here stays in Studio and is not saved to a file.";
export const SCRIPT_SYNC_ERRORED_NOTE = "Studio's Script Sync of this script stopped on an error, so an edit here is not saved to its file until the user resolves the sync in Studio (Script Sync in the Explorer's context menu).";

/** The persistence fields for a runtime `scriptSync` value; none when the script is not under a synced instance. */
export function scriptSyncPersistence(state: unknown): Record<string, unknown> {
  switch (state) {
    case 'synced': return { persistence: 'script_sync' };
    case 'skipped': return { persistence: 'studio_only', persistenceNote: SCRIPT_SYNC_SKIPPED_NOTE };
    case 'errored': return { persistence: 'studio_only', persistenceNote: SCRIPT_SYNC_ERRORED_NOTE };
    default: return {};
  }
}

/**
 * A runtime write result with its raw `scriptSync` field given as
 * persistence. A failed write keeps only its error fields: nothing changed,
 * so where an edit would have gone says nothing.
 */
export function withScriptSync<T extends Record<string, unknown> | null | undefined>(result: T): T {
  if (!result || !('scriptSync' in result)) return result;
  const { scriptSync, ...rest } = result;
  return (rest.error ? rest : { ...rest, ...scriptSyncPersistence(scriptSync) }) as T;
}
