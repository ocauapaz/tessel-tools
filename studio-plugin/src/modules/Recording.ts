const ChangeHistoryService = game.GetService("ChangeHistoryService");

type RecordingId = string | undefined;

/**
 * Studio's `execute_luau`, which carries every call to this runtime, records one undo step around the call, and no
 * other recording opens inside it: `TryBeginRecording` gives nil (live on 0.752, where one undo took back one call).
 * The call is the undo step then. There is nothing here to finish, and nothing can cancel it, so a handler that fails
 * puts back what it changed itself.
 */
const STUDIO_RECORDING = "studio";

/**
 * Turns on a headless Studio's history, which starts off there: nothing was an undo step, and Undo answered
 * "ChangeHistoryService is disabled" (live on 0.752). Studio records each call from the next one on. A Studio with a
 * window records the call this runs in, so its history is on already.
 */
function enableHistory(): void {
	if (!ChangeHistoryService.IsRecordingInProgress()) ChangeHistoryService.SetEnabled(true);
}

function beginRecording(actionName: string): RecordingId {
	const [success, result] = pcall(() => ChangeHistoryService.TryBeginRecording(`MCP: ${actionName}`));
	if (success && result !== undefined) return result;
	return ChangeHistoryService.IsRecordingInProgress() ? STUDIO_RECORDING : undefined;
}

function finishRecording(recordingId: RecordingId, shouldCommit: boolean) {
	if (recordingId === undefined || recordingId === STUDIO_RECORDING) return;

	const operation = shouldCommit
		? Enum.FinishRecordingOperation.Commit
		: Enum.FinishRecordingOperation.Cancel;

	pcall(() => {
		ChangeHistoryService.FinishRecording(recordingId, operation);
	});
}

export = {
	enableHistory,
	beginRecording,
	finishRecording,
};
