import Utils from "../Utils";
import Recording from "../Recording";
import CharacterBuilder = require("../avatar/CharacterBuilder");
import { HttpService } from "@rbxts/services";

/**
 * `build_character`: a character from catalog items, built by the Catalog
 * Character Builder's own code (`avatar/CharacterBuilder.lua`) inside one
 * undo recording. The model carries its recipe in `AvatarRecipe`, and the ids
 * that did not make it onto the body in `AvatarFailedItems`, which
 * `capture_character` reads for its free checks.
 */
function buildCharacter(requestData: Record<string, unknown>) {
	const parentPath = typeIs(requestData.parent, "string") ? requestData.parent : "Workspace";
	const parent = Utils.getInstanceByPath(parentPath);
	if (parent === undefined) {
		return { error: `The parent ${parentPath} does not exist in this place. Create the folder first, or leave parent out for Workspace.` };
	}

	// Building again under the same name replaces the model build_character made
	// before, in its place: the old one would otherwise stand inside the new, and
	// a path read by name would find it first. A model without a recipe is left.
	const name = typeIs(requestData.name, "string") ? requestData.name : "";
	const found = name === "" ? undefined : parent.FindFirstChild(name);
	const previous = found !== undefined && found.IsA("Model") && found.GetAttribute("AvatarRecipe") !== undefined ? found : undefined;

	const recording = Recording.beginRecording("Build character");
	const [ok, result] = pcall(() =>
		CharacterBuilder.build({
			parent,
			rig: requestData.rig === "R6" ? "R6" : "R15",
			ids: requestData.ids as number[],
			bodyColor: requestData.bodyColor as { r: number; g: number; b: number },
			gradient: requestData.gradient,
			head: requestData.head === "normal" ? "normal" : "transparent",
			name: requestData.name as string,
		}),
	);

	if (!ok) {
		Recording.finishRecording(recording, false);
		return { error: `Building the character failed: ${tostring(result)}` };
	}

	const model = result.model;
	if (model === undefined) {
		Recording.finishRecording(recording, false);
		return { error: "No character was built.", errors: result.errors, items: result.items };
	}

	const position = requestData.position as { x?: number; y?: number; z?: number } | undefined;
	if (position !== undefined && typeIs(position.x, "number") && typeIs(position.y, "number") && typeIs(position.z, "number")) {
		model.PivotTo(new CFrame(position.x, position.y, position.z));
	} else if (previous !== undefined) {
		model.PivotTo(previous.GetPivot());
	}
	const replaced = previous?.GetFullName();
	previous?.Destroy();

	const failed = result.items.filter((item) => !item.applied).map((item) => item.id);
	if (failed.size() > 0) model.SetAttribute("AvatarFailedItems", HttpService.JSONEncode(failed));

	Recording.finishRecording(recording, true);
	return {
		path: model.GetFullName(),
		...(replaced === undefined ? {} : { replaced }),
		items: result.items,
		warnings: result.warnings,
		errors: result.errors,
		recipe: result.recipe,
	};
}

export = {
	buildCharacter,
};
