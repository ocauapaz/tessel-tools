/** The changes one call makes to the place, each kept with the way back. */
interface PlaceChanges {
	/** Sets a property. */
	set: <T extends Instance, K extends keyof T>(target: T, property: K, value: T[K]) => void;
	/** Runs a change whose way back is `back`. */
	run: (change: () => void, back: () => void) => void;
	/** Parents a new instance; the way back destroys it. */
	add: (made: Instance, parent: Instance) => void;
	/** Takes an instance out. Its parent is cleared, not the instance destroyed, so it can go back. */
	remove: (target: Instance) => void;
	/** Puts every change back, the last one first, and answers why one could not go back. */
	undo: () => string[];
}

/**
 * Starts the list of a call's changes. The call puts them back itself when it fails, as nothing here can cancel the
 * undo step Studio records around it (`Recording`).
 */
export function placeChanges(): PlaceChanges {
	const backs: Array<() => void> = [];
	const run = (change: () => void, back: () => void) => {
		// Kept first, so a change that fails halfway goes back too.
		backs.push(back);
		change();
	};
	return {
		run,
		set: (target, property, value) => {
			const previous = target[property];
			run(() => { target[property] = value; }, () => { target[property] = previous; });
		},
		add: (made, parent) => run(() => { made.Parent = parent; }, () => made.Destroy()),
		remove: (target) => {
			const parent = target.Parent;
			run(() => { target.Parent = undefined; }, () => { target.Parent = parent; });
		},
		undo: () => {
			const problems: string[] = [];
			for (let i = backs.size() - 1; i >= 0; i--) {
				const [ok, reason] = pcall(backs[i]);
				if (!ok) problems.push(tostring(reason));
			}
			return problems;
		},
	};
}
