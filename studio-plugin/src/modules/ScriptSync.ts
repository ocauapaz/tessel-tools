/**
 * Studio's own Script Sync (File > Script Sync), read through
 * InstanceFileSyncService: whether a script is kept in step with a Luau file
 * on disk. Studio saves an edit made here to the file, and applies an edit of
 * the file here, so a host must know which of the two a script is.
 *
 * The service is optional: a Studio build without Script Sync has none, and
 * the edit and inspector peers may not answer for it. Its absence, or a read
 * that fails, leaves the field out, as a place with nothing synced does.
 */

export type ScriptSyncState = "synced" | "errored" | "skipped";

const [hasService, service] = pcall(() => game.GetService("InstanceFileSyncService"));
const fileSync = hasService ? service : undefined;

/**
 * By the item's name: the bundled types predate `AncestorErrored`, and a name
 * a newer Studio adds is simply not one of these.
 */
function stateOf(status: Enum.InstanceFileSyncStatus): ScriptSyncState | undefined {
	const name = status.Name as string;
	if (name === "SyncedAsRoot" || name === "SyncedAsDescendant") return "synced";
	if (name === "Errored" || name === "AncestorErrored") return "errored";
	return undefined;
}

/**
 * `synced` when Script Sync keeps the script in step with its file, `errored`
 * when its sync stopped on an error, `skipped` when an ancestor is synced but
 * the script is not (Script Sync skips a script with attributes or tags, or a
 * name a file cannot hold), and undefined when nothing above it is synced.
 */
function scriptSyncState(instance: Instance): ScriptSyncState | undefined {
	if (fileSync === undefined) return undefined;
	const [ok, state] = pcall((): ScriptSyncState | undefined => {
		const own = stateOf(fileSync.GetStatus(instance));
		if (own !== undefined) return own;
		let ancestor = instance.Parent;
		while (ancestor !== undefined && ancestor !== game) {
			const above = stateOf(fileSync.GetStatus(ancestor));
			if (above === "synced") return "skipped";
			if (above === "errored") return "errored";
			ancestor = ancestor.Parent;
		}
		return undefined;
	});
	return ok ? state : undefined;
}

/** The `scriptSync` field of a script read or write, or nothing when the script is not under a synced instance. */
export function scriptSyncField(instance: Instance): { scriptSync?: ScriptSyncState } {
	const state = scriptSyncState(instance);
	return state === undefined ? {} : { scriptSync: state };
}
