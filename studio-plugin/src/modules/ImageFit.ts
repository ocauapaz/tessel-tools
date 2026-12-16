/**
 * fitImageForModels (packages/core/src/image-fit.ts) in Studio: the same size and the same block average, so a
 * capture shrunk here has the pixels node would have made, and only a third of the raw RGBA crosses the MCP.
 */

/** The size a model takes for a width x height image, or undefined when it takes the image as it is. */
export function fittedSize(width: number, height: number, maxEdge: number, maxPixels: number): [number, number] | undefined {
	const scale = math.min(1, maxEdge / math.max(width, height), math.sqrt(maxPixels / (width * height)));
	if (scale >= 1) return undefined;
	return [math.max(1, math.floor(width * scale)), math.max(1, math.floor(height * scale))];
}

/** The most source pixels of one block whose channel sums still fit the 16 bits the quick path gives each. */
const MAX_QUICK_BLOCK = 257;

/**
 * downscaleRgba: each target pixel is the rounded average of the source block it covers.
 *
 * This loop runs over every source pixel of every capture larger than a model takes (a 1080p viewport is two
 * million), in Studio's interpreter. The quick path reads a pixel as one 32-bit number and adds its four channels
 * as two sums of two 16-bit halves, in numeric `for` loops ($range), which the Luau VM runs several times faster
 * than a byte at a time in `while` loops. It gives the same pixels as the plain path, which stays for a block
 * whose sums would not fit (a shrink of more than sixteen times).
 */
export function boxDownscale(rgba: buffer, width: number, height: number, targetWidth: number, targetHeight: number): buffer {
	const largestBlock = (math.floor(width / targetWidth) + 2) * (math.floor(height / targetHeight) + 2);
	if (largestBlock > MAX_QUICK_BLOCK || targetWidth < 1 || targetHeight < 1) {
		return boxDownscalePlain(rgba, width, height, targetWidth, targetHeight);
	}
	const out = buffer.create(targetWidth * targetHeight * 4);
	// The columns of a block are the same on every row: where each starts, and its last pixel, in bytes.
	const starts: number[] = [];
	const lasts: number[] = [];
	const widths: number[] = [];
	for (const x of $range(0, targetWidth - 1)) {
		const left = math.floor((x * width) / targetWidth);
		const right = math.max(left + 1, math.floor(((x + 1) * width) / targetWidth));
		starts[x] = left * 4;
		lasts[x] = (right - 1) * 4;
		widths[x] = right - left;
	}
	let at = 0;
	for (const y of $range(0, targetHeight - 1)) {
		const top = math.floor((y * height) / targetHeight);
		const bottom = math.max(top + 1, math.floor(((y + 1) * height) / targetHeight));
		const rows = bottom - top;
		for (const x of $range(0, targetWidth - 1)) {
			const first = starts[x];
			const last = lasts[x];
			// Red and blue in one sum, green and alpha in the other: each channel in its own 16 bits.
			let redBlue = 0;
			let greenAlpha = 0;
			for (const row of $range(top, bottom - 1)) {
				const line = row * width * 4;
				for (const i of $range(line + first, line + last, 4)) {
					const pixel = buffer.readu32(rgba, i);
					redBlue += bit32.band(pixel, 0x00ff00ff);
					greenAlpha += bit32.band(bit32.rshift(pixel, 8), 0x00ff00ff);
				}
			}
			const count = rows * widths[x];
			const r = math.round(bit32.band(redBlue, 0xffff) / count);
			const b = math.round(bit32.rshift(redBlue, 16) / count);
			const g = math.round(bit32.band(greenAlpha, 0xffff) / count);
			const a = math.round(bit32.rshift(greenAlpha, 16) / count);
			buffer.writeu32(out, at, r + g * 256 + b * 65536 + a * 16777216);
			at += 4;
		}
	}
	return out;
}

/** The same average, a byte at a time: for a block too large for the quick path's sums. */
export function boxDownscalePlain(rgba: buffer, width: number, height: number, targetWidth: number, targetHeight: number): buffer {
	const out = buffer.create(targetWidth * targetHeight * 4);
	for (let y = 0; y < targetHeight; y++) {
		const top = math.floor((y * height) / targetHeight);
		const bottom = math.max(top + 1, math.floor(((y + 1) * height) / targetHeight));
		for (let x = 0; x < targetWidth; x++) {
			const left = math.floor((x * width) / targetWidth);
			const right = math.max(left + 1, math.floor(((x + 1) * width) / targetWidth));
			let r = 0;
			let g = 0;
			let b = 0;
			let a = 0;
			for (let row = top; row < bottom; row++) {
				const ending = (row * width + right) * 4;
				for (let i = (row * width + left) * 4; i < ending; i += 4) {
					r += buffer.readu8(rgba, i);
					g += buffer.readu8(rgba, i + 1);
					b += buffer.readu8(rgba, i + 2);
					a += buffer.readu8(rgba, i + 3);
				}
			}
			const count = (bottom - top) * (right - left);
			const at = (y * targetWidth + x) * 4;
			buffer.writeu8(out, at, math.round(r / count));
			buffer.writeu8(out, at + 1, math.round(g / count));
			buffer.writeu8(out, at + 2, math.round(b / count));
			buffer.writeu8(out, at + 3, math.round(a / count));
		}
	}
	return out;
}
