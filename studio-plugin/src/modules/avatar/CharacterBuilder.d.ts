// Types for CharacterBuilder.lua, the Catalog Character Builder's character
// code, which roblox-ts copies into the build as it is.

export type AvatarHead = "normal" | "transparent";

export interface BuildOptions {
	parent: Instance;
	rig: "R15" | "R6";
	ids: number[];
	bodyColor: { r: number; g: number; b: number };
	gradient?: unknown;
	head: AvatarHead;
	name: string;
}

export interface BuiltItem {
	id: number;
	type: string;
	name: string;
	creator: string;
	applied: boolean;
	reason?: string;
}

export interface BuildResult {
	model?: Model;
	items: BuiltItem[];
	warnings: string[];
	errors: string[];
	/** The JSON the model carries in its AvatarRecipe attribute; empty when nothing was built. */
	recipe: string;
}

declare const CharacterBuilder: {
	build(this: void, options: BuildOptions): BuildResult;
};

export = CharacterBuilder;
