/**
 * An instance tree as text, one line each: its name, its class, and only the properties, attributes and tags that
 * differ from a new instance of the class.
 *
 * Agents wrote this dump by hand in Luau: 207 calls of two weeks walked a tree to read AnchorPoint, Thickness,
 * AspectRatio, Padding or FontFace, which no typed read answered (2026-12-22). The engine's own reflection gives the
 * properties of any class, so no class needs a list here. A value has the form the write tools take (Utils
 * converts it back): an array for a vector, a UDim2 or a color, an item's name for an Enum.
 */
interface ReflectedProperty {
	Name: string;
	Permits?: { Read?: unknown };
	Display?: { DeprecationMessage?: string };
}

/** Said elsewhere on the line, or a second name of a property the line has. */
const LEFT_OUT = new Set<string>([
	"Name", "Parent", "ClassName", "Archivable", "Source",
	"Font", "BrickColor", "TextColor", "BackgroundColor", "BorderColor", "Localize",
]);
/** What an instance with a CFrame, a Position and an Orientation says again. */
const SAME_AS_POSITION = new Set<string>([
	"CFrame", "Rotation", "Axis", "SecondaryAxis", "WorldCFrame", "WorldPosition", "WorldOrientation", "WorldAxis", "WorldSecondaryAxis",
]);
const MAX_STRING_CHARS = 200;
const MAX_NAMED_BRANCHES = 20;

const propertiesByClass = new Map<string, string[]>();

/** The properties of a class that a script can read and that can differ from their default, asked of the engine once. */
function propertiesOf(instance: Instance): string[] {
	const known = propertiesByClass.get(instance.ClassName);
	if (known !== undefined) return known;
	const reflected = game.GetService("ReflectionService").GetPropertiesOfClass(instance.ClassName) as ReflectedProperty[];
	const readable = new Set<string>();
	for (const property of reflected) {
		if (property.Permits?.Read !== undefined && property.Display?.DeprecationMessage === undefined) readable.add(property.Name);
	}
	const placed = readable.has("CFrame") && readable.has("Position") && readable.has("Orientation");
	const names: string[] = [];
	for (const property of reflected) {
		const name = property.Name;
		if (!readable.has(name) || LEFT_OUT.has(name) || (placed && SAME_AS_POSITION.has(name))) continue;
		if (string.sub(name, 1, 8) === "Assembly") continue;
		// The engine refuses the question for a read-only property: it has no default to differ from.
		if (pcall(() => instance.IsPropertyModified(name))[0]) names.push(name);
	}
	propertiesByClass.set(instance.ClassName, names);
	return names;
}

/** A number short enough to read and near enough to write back. */
function numberText(value: number): string {
	const size = math.abs(value);
	// Below this it is what a turned or welded part leaves where a zero was; a negative zero reads as one too.
	if (size < 0.00001) return "0";
	return size < 0.01 ? string.format("%.3g", value) : tostring(math.round(value * 10000) / 10000);
}

const list = (...values: number[]): string => `[${values.map(numberText).join(",")}]`;
const color = (value: Color3): string => list(value.R, value.G, value.B);

function quoted(value: string): string {
	const size = value.size();
	const text = game.GetService("HttpService").JSONEncode(size > MAX_STRING_CHARS ? string.sub(value, 1, MAX_STRING_CHARS) : value);
	return size > MAX_STRING_CHARS ? `${text}(+${size - MAX_STRING_CHARS} characters)` : text;
}

/** Keypoints, or the value alone when the whole sequence has one and no envelope. */
function sequenceText(points: Array<{ time: number; value: string; envelope: number }>): string {
	const first = points[0].value;
	if (points.every((point) => point.value === first && point.envelope === 0)) return first;
	return `[${points.map(({ time, value, envelope }) =>
		`{time:${numberText(time)},value:${value}${envelope === 0 ? "" : `,envelope:${numberText(envelope)}`}}`).join(",")}]`;
}

function valueText(value: unknown, pathOf: (instance: Instance) => string): string {
	if (value === undefined) return "nil";
	const kind: string = typeOf(value);
	if (kind === "string") return quoted(value as string);
	if (kind === "number") return numberText(value as number);
	if (kind === "EnumItem") return (value as EnumItem).Name;
	if (kind === "Instance") return pathOf(value as Instance);
	if (kind === "Color3") return color(value as Color3);
	if (kind === "Vector2") {
		const v = value as Vector2;
		return list(v.X, v.Y);
	}
	if (kind === "Vector3") {
		const v = value as Vector3;
		return list(v.X, v.Y, v.Z);
	}
	if (kind === "UDim") {
		const v = value as UDim;
		return list(v.Scale, v.Offset);
	}
	if (kind === "UDim2") {
		const v = value as UDim2;
		return list(v.X.Scale, v.X.Offset, v.Y.Scale, v.Y.Offset);
	}
	if (kind === "Rect") {
		const v = value as Rect;
		return list(v.Min.X, v.Min.Y, v.Max.X, v.Max.Y);
	}
	if (kind === "NumberRange") {
		const v = value as NumberRange;
		return list(v.Min, v.Max);
	}
	if (kind === "CFrame") {
		const v = value as CFrame;
		const [x, y, z] = v.ToOrientation();
		return `{position:${list(v.X, v.Y, v.Z)},rotation:${list(math.deg(x), math.deg(y), math.deg(z))}}`;
	}
	if (kind === "NumberSequence") {
		return sequenceText((value as NumberSequence).Keypoints.map((point) => ({
			time: point.Time, value: numberText(point.Value), envelope: point.Envelope,
		})));
	}
	if (kind === "ColorSequence") {
		return sequenceText((value as ColorSequence).Keypoints.map((point) => ({ time: point.Time, value: color(point.Value), envelope: 0 })));
	}
	if (kind === "Font") {
		const v = value as Font;
		const family = string.match(v.Family, "([^/]+)%.json$")[0] ?? v.Family;
		return `{Family:"${family}"${v.Weight.Name === "Regular" ? "" : `,Weight:"${v.Weight.Name}"`}${v.Style.Name === "Normal" ? "" : `,Style:"${v.Style.Name}"`}}`;
	}
	if (kind === "Content") return quoted((value as unknown as { Uri?: string }).Uri ?? tostring(value));
	return tostring(value);
}

/**
 * Without what a second property says again: ImageContent beside Image, SkyboxBackContent beside SkyboxBk, and the four
 * corners of a UICorner beside its CornerRadius. One that says something else (an EditableImage, one round corner) stays.
 */
function withoutEchoes(changed: Map<string, string>): Map<string, string> {
	const told = new Set<string>();
	for (const [name, text] of pairs(changed)) if (string.match(name, "Content$")[0] === undefined) told.add(text);
	const corner = changed.get("CornerRadius");
	const kept = new Map<string, string>();
	for (const [name, text] of pairs(changed)) {
		if (string.match(name, "Content$")[0] !== undefined && told.has(text)) continue;
		if (name !== "CornerRadius" && text === corner && string.match(name, "Radius$")[0] !== undefined) continue;
		kept.set(name, text);
	}
	return kept;
}

/** Every property of the instance that differs from a new one of its class, as text by name. */
function changedProperties(instance: Instance, pathOf: (instance: Instance) => string): Map<string, string> {
	const changed = new Map<string, string>();
	for (const name of propertiesOf(instance)) {
		if (instance.IsPropertyModified(name)) changed.set(name, valueText((instance as unknown as Record<string, unknown>)[name], pathOf));
	}
	return withoutEchoes(changed);
}

interface OutlineTools {
	pathOf: (instance: Instance) => string;
	refOf: (instance: Instance) => string;
	linesOf: (source: LuaSourceContainer) => number;
}

function instanceLine(instance: Instance, depth: number, twin: boolean, tools: OutlineTools): string {
	const words = [`${string.rep("  ", depth)}${instance.Name} : ${instance.ClassName}`];
	const changed = changedProperties(instance, tools.pathOf);
	// In the engine's own order, so two instances of a class read alike.
	for (const name of propertiesOf(instance)) {
		const text = changed.get(name);
		if (text !== undefined) words.push(`${name}=${text}`);
	}
	for (const [name, value] of pairs(instance.GetAttributes())) words.push(`@${name}=${valueText(value, tools.pathOf)}`);
	for (const tag of instance.GetTags()) words.push(`#${tag}`);
	if (instance.IsA("LuaSourceContainer")) words.push(`lines=${tools.linesOf(instance)}`);
	// Two siblings of one name share one path: only a ref tells them apart.
	if (twin) words.push(`ref=${tools.refOf(instance)}`);
	return words.join(" ");
}

/** The outline of `root` down to `maxDepth` levels, within `maxChars`: whole lines, and what was left out by name. */
function outline(root: Instance, maxDepth: number, maxChars: number, tools: OutlineTools): Record<string, unknown> {
	const lines: string[] = [];
	const leftOut: string[] = [];
	let chars = 0;
	let full = false;
	const visit = (instance: Instance, depth: number, twin: boolean) => {
		if (!full) {
			const children = instance.GetChildren();
			const deeper = depth < maxDepth;
			const line = `${instanceLine(instance, depth, twin, tools)}${deeper || children.size() === 0 ? "" : ` (${children.size()} children below)`}`;
			if (chars + line.size() + 1 <= maxChars || lines.size() === 0) {
				lines.push(line);
				chars += line.size() + 1;
				if (!deeper) return;
				const counts = new Map<string, number>();
				for (const child of children) counts.set(child.Name, (counts.get(child.Name) ?? 0) + 1);
				for (const child of children) visit(child, depth + 1, counts.get(child.Name)! > 1);
				return;
			}
			full = true;
		}
		// The branches cut off, each by the highest instance of it that is not shown.
		if (leftOut.size() <= MAX_NAMED_BRANCHES) leftOut.push(tools.pathOf(instance));
	};
	visit(root, 0, false);
	const total = root.GetDescendants().size() + 1;
	const named = leftOut.size() > MAX_NAMED_BRANCHES ? "" : `: ${leftOut.join(", ")}`;
	return {
		instances: total,
		shown: lines.size(),
		...(full ? { truncated: `The outline is full. Left out, each with everything below it${named}. Pass one of these as path, or a smaller maxDepth.` } : {}),
		outline: lines.join("\n"),
	};
}

export = { changedProperties, outline };
