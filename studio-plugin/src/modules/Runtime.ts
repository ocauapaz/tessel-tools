import { HttpService, RunService } from "@rbxts/services";
import * as RenderMonitor from "./RenderMonitor";
import RuntimeLogBuffer from "./RuntimeLogBuffer";
import Recording from "./Recording";
import QueryHandlers from "./handlers/QueryHandlers";
import PropertyHandlers from "./handlers/PropertyHandlers";
import BuildHandlers from "./handlers/BuildHandlers";
import AnimationHandlers from "./handlers/AnimationHandlers";
import AvatarHandlers from "./handlers/AvatarHandlers";
import ScriptHandlers from "./handlers/ScriptHandlers";
import MetadataHandlers from "./handlers/MetadataHandlers";
import TestHandlers from "./handlers/TestHandlers";
import AssetHandlers from "./handlers/AssetHandlers";
import CaptureHandlers from "./handlers/CaptureHandlers";
import InputHandlers from "./handlers/InputHandlers";
import LogHandlers from "./handlers/LogHandlers";
import SerializationHandlers from "./handlers/SerializationHandlers";
import MemoryHandlers from "./handlers/MemoryHandlers";
import SceneAnalysisHandlers from "./handlers/SceneAnalysisHandlers";
import BreakpointHandlers from "./handlers/BreakpointHandlers";
import ScriptProfilerHandlers from "./handlers/ScriptProfilerHandlers";
import MicroProfilerHandlers from "./handlers/MicroProfilerHandlers";
import GenerateModelHandlers from "./handlers/GenerateModelHandlers";
import EvalRuntimeHandlers from "./handlers/EvalRuntimeHandlers";
import UIInspectionHandlers from "./handlers/UIInspectionHandlers";
import UIInteractionHandlers from "./handlers/UIInteractionHandlers";

/**
 * Tessel's Studio runtime: every handler, answered through Studio's built-in
 * MCP. `scripts/build-runtime.mjs` compiles this module and the handlers into
 * one Luau chunk. The bridge sends that chunk once to the built-in
 * `execute_luau` of each DataModel, and the chunk keeps the runtime in that
 * DataModel's `_G`; every request after that is one `execute_luau` that calls
 * `dispatch`. Nothing here opens a connection: the built-in MCP refuses all
 * network from its VM, so the answer goes back as the call's own result.
 */

type Handler = (data: Record<string, unknown>) => unknown;

/** Where the runtime keeps what a plugin kept in its settings: the DataModel's `_G`, through the chunk. */
interface SettingsStore {
	GetSetting(key: string): unknown;
	SetSetting(key: string, value: unknown): void;
}

const routeMap: Record<string, Handler> = {
	"/api/place-info": QueryHandlers.getPlaceInfo,
	"/api/search-objects": QueryHandlers.searchObjects,
	"/api/instance-properties": QueryHandlers.getInstanceProperties,
	"/api/project-structure": QueryHandlers.getProjectStructure,
	"/api/grep-scripts": QueryHandlers.grepScripts,

	"/api/set-properties": PropertyHandlers.setProperties,
	"/api/build-instances": BuildHandlers.buildInstances,
	"/api/build-character": AvatarHandlers.buildCharacter,
	"/api/preview-animation": AnimationHandlers.previewAnimation,
	"/api/build-animation": AnimationHandlers.buildAnimation,
	"/api/animation-publish-info": AnimationHandlers.animationPublishInfo,
	"/api/animation-read-back": AnimationHandlers.animationReadBack,
	"/api/animation-wire": AnimationHandlers.animationWire,
	"/api/animation-wire-model": AnimationHandlers.animationWireModel,
	"/api/animation-verify-model": AnimationHandlers.animationVerifyModel,
	"/api/animation-rig": AnimationHandlers.animationRig,
	"/api/animation-verify": AnimationHandlers.animationVerify,
	"/api/animation-rig-meshes": AnimationHandlers.animationRigMeshes,
	"/api/animation-read-rig": AnimationHandlers.animationReadRig,
	"/api/animation-read-meshes": AnimationHandlers.animationReadMeshes,
	"/api/animation-read-pieces": AnimationHandlers.animationReadPieces,
	"/api/animation-build-rig": AnimationHandlers.animationBuildRig,
	"/api/animation-declare-rig": AnimationHandlers.animationDeclareRig,

	"/api/get-script-source": ScriptHandlers.getScriptSource,
	"/api/set-script-source": ScriptHandlers.setScriptSource,
	"/api/edit-script-lines": ScriptHandlers.editScriptLines,
	"/api/edit-script-batch": ScriptHandlers.editScriptBatch,
	"/api/insert-script-lines": ScriptHandlers.insertScriptLines,
	"/api/delete-script-lines": ScriptHandlers.deleteScriptLines,

	"/api/get-attributes": MetadataHandlers.getAttributes,
	"/api/get-selection": MetadataHandlers.getSelection,
	"/api/set-selection": MetadataHandlers.setSelection,
	"/api/open-script": MetadataHandlers.openScript,
	"/api/focus-viewport": MetadataHandlers.focusViewport,
	"/api/execute-luau": MetadataHandlers.executeLuau,
	"/api/eval-runtime": EvalRuntimeHandlers.evalRuntime,

	"/api/start-playtest": TestHandlers.startPlaytest,
	"/api/stop-playtest": TestHandlers.stopPlaytest,
	"/api/multiplayer-test-start": TestHandlers.multiplayerTestStart,
	"/api/multiplayer-test-state": TestHandlers.multiplayerTestState,
	"/api/multiplayer-test-add-players": TestHandlers.multiplayerTestAddPlayers,
	"/api/multiplayer-test-leave-client": TestHandlers.multiplayerTestLeaveClient,
	"/api/multiplayer-test-end": TestHandlers.multiplayerTestEnd,
	"/api/runtime-peer-report": TestHandlers.runtimePeerReport,

	"/api/insert-asset": AssetHandlers.insertAsset,
	"/api/preview-asset": AssetHandlers.previewAsset,

	"/api/capture-screenshot": CaptureHandlers.captureScreenshot,
	"/api/capture-begin": CaptureHandlers.captureBegin,
	"/api/capture-read": CaptureHandlers.captureRead,
	"/api/simulate-mouse-input": InputHandlers.simulateMouseInput,
	"/api/simulate-keyboard-input": InputHandlers.simulateKeyboardInput,
	"/api/inspect-ui": UIInspectionHandlers.inspectUi,
	"/api/interact-ui": UIInteractionHandlers.interactUi,

	"/api/find-and-replace-in-scripts": ScriptHandlers.findAndReplaceInScripts,

	"/api/get-runtime-logs": LogHandlers.getRuntimeLogs,
	"/api/breakpoints": BreakpointHandlers.breakpoints,
	"/api/capture-script-profiler": ScriptProfilerHandlers.captureScriptProfiler,
	"/api/capture-micro-profiler": MicroProfilerHandlers.captureMicroProfiler,
	"/api/generate-model": GenerateModelHandlers.generateModel,

	"/api/export-rbxm": SerializationHandlers.exportRbxm,
	"/api/import-rbxm": SerializationHandlers.importRbxm,

	"/api/get-memory-breakdown": MemoryHandlers.getMemoryBreakdown,
	"/api/get-scene-analysis": SceneAnalysisHandlers.getSceneAnalysis,
};

let booted = false;

type KeptLog = ReturnType<typeof RuntimeLogBuffer.stop>;

/**
 * Starts what runs between calls (the Output buffer, the frame clock and Edit's undo history), once per DataModel.
 * `kept` is what `stop` gave of an older version that this one replaces: Tessel was updated with Studio open.
 */
function boot(settings: SettingsStore, kept?: KeptLog): void {
	if (booted) return;
	booted = true;
	RenderMonitor.start();
	RuntimeLogBuffer.install(kept);
	BreakpointHandlers.init(settings as unknown as Plugin);
	if (RunService.IsEdit()) {
		task.spawn(Recording.enableHistory);
		task.spawn(QueryHandlers.readPublishedName);
	}
}

/** Ends what runs between calls, and gives the Output buffer to the version that boots next. */
function stop(): KeptLog {
	RenderMonitor.stop();
	return RuntimeLogBuffer.stop();
}

/** Answers one request. `body` is the request data as JSON, and the answer is JSON too. */
function dispatch(endpoint: string, body: string): string {
	const handler = routeMap[endpoint];
	if (handler === undefined) return HttpService.JSONEncode({ error: `Unknown endpoint: ${endpoint}` });
	const [decodeOk, decoded] = pcall(() => HttpService.JSONDecode(body));
	if (!decodeOk || !typeIs(decoded, "table")) {
		return HttpService.JSONEncode({ error: `The request data for ${endpoint} is not a JSON object.` });
	}
	const [handlerOk, result] = pcall(() => handler(decoded as Record<string, unknown>));
	if (!handlerOk) return HttpService.JSONEncode({ error: `${endpoint} failed: ${tostring(result)}` });
	const [encodeOk, encoded] = pcall(() => HttpService.JSONEncode(result === undefined ? {} : result));
	if (!encodeOk) return HttpService.JSONEncode({ error: `The answer of ${endpoint} is not JSON: ${tostring(encoded)}` });
	return encoded as string;
}

export = { boot, dispatch, stop };
