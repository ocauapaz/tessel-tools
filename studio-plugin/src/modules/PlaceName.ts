/** True for a name that names nothing: empty, blank, or the `#` signs Roblox's text filter answers in place of a hidden name. */
function namesNothing(name: string): boolean {
	for (let index = 1; index <= name.size(); index++) {
		const character = name.sub(index, index);
		if (character !== "#" && character !== " " && character !== "\t" && character !== "\n" && character !== "\r") {
			return false;
		}
	}
	return true;
}

/**
 * What to call the place: its published name, else the place file's name (the
 * DataModel's), else its PlaceId, else "Unpublished place". Never a name the
 * text filter hid, which `GetProductInfoAsync` returns as `########`.
 */
export function placeDisplayName(publishedName: unknown, dataModelName: string, placeId: number): string {
	if (typeIs(publishedName, "string") && !namesNothing(publishedName)) return publishedName;
	if (!namesNothing(dataModelName)) return dataModelName;
	return placeId > 0 ? `PlaceId ${placeId}` : "Unpublished place";
}

// One entry per runtime. Never retain a local file name, a failed lookup or a filtered name.
let published: { placeId: number; name: string; expires: number } | undefined;

export function publishedPlaceName(placeId: number, now: number, lookup: (id: number) => string | undefined): string | undefined {
	if (placeId <= 0) return undefined;
	if (published && published.placeId === placeId && now < published.expires) return published.name;

	const name = lookup(placeId);
	if (!typeIs(name, "string") || namesNothing(name)) return undefined;
	published = { placeId, name, expires: now + 3600 };
	return name;
}
