/**
 * Produces a stable, session-local revision token for exact script source.
 *
 * The source length is measured in Luau string bytes, and the hash consumes
 * those same bytes.  Keeping the length in the token makes distinct-length
 * values unambiguous even if both 32-bit hash components happen to match.
 */
export function sourceRevision(source: string): string {
	const byteLength = source.size();
	let hashA = 5381;
	let hashB = 0;

	// Independent byte-wise djb2 and sdbm recurrences. Both multiplications stay
	// below 2^53, so Luau evaluates every intermediate integer exactly.
	//
	// Every script read and write computes this over the whole source, two or
	// three times for a write: the bytes are taken eight at a call in a numeric
	// `for` ($range), which the Luau VM runs several times faster than a
	// `while` loop with a call for each byte. The recurrences are the same.
	const whole = byteLength - (byteLength % 8);
	for (const index of $range(1, whole, 8)) {
		const [b1, b2, b3, b4, b5, b6, b7, b8] = string.byte(source, index, index + 7);
		hashA = (hashA * 33 + b1) % 4294967296;
		hashB = (hashB * 65599 + b1) % 4294967296;
		hashA = (hashA * 33 + b2) % 4294967296;
		hashB = (hashB * 65599 + b2) % 4294967296;
		hashA = (hashA * 33 + b3) % 4294967296;
		hashB = (hashB * 65599 + b3) % 4294967296;
		hashA = (hashA * 33 + b4) % 4294967296;
		hashB = (hashB * 65599 + b4) % 4294967296;
		hashA = (hashA * 33 + b5) % 4294967296;
		hashB = (hashB * 65599 + b5) % 4294967296;
		hashA = (hashA * 33 + b6) % 4294967296;
		hashB = (hashB * 65599 + b6) % 4294967296;
		hashA = (hashA * 33 + b7) % 4294967296;
		hashB = (hashB * 65599 + b7) % 4294967296;
		hashA = (hashA * 33 + b8) % 4294967296;
		hashB = (hashB * 65599 + b8) % 4294967296;
	}
	for (const index of $range(whole + 1, byteLength)) {
		const byte = string.byte(source, index)[0];
		hashA = (hashA * 33 + byte) % 4294967296;
		hashB = (hashB * 65599 + byte) % 4294967296;
	}

	return `sr1:${tostring(byteLength)}:${string.format("%08x", hashA)}${string.format("%08x", hashB)}`;
}
