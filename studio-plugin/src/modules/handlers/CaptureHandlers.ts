import { boxDownscale, fittedSize } from "../ImageFit";
import * as RenderMonitor from "../RenderMonitor";

const CaptureService = game.GetService("CaptureService");
const AssetService = game.GetService("AssetService");

const MAX_TILE_SIZE = 1024;
const MAX_RAW_PIXEL_BYTES = 36 * 1024 * 1024;
const MAX_CREATED_IMAGE_DIM = 2048;
const BASE64_CHARS = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const PAD_BYTE = string.byte("=")[0];

const B64: number[] = [];
for (let i = 0; i < 64; i++) {
	B64[i] = string.byte(BASE64_CHARS, i + 1)[0];
}

// EncodingService is not in @rbxts/types' services; SerializationHandlers uses it the same way.
type EncodingServiceShape = {
	Base64Encode(this: EncodingServiceShape, input: buffer): buffer;
	CompressBuffer(this: EncodingServiceShape, input: buffer, algorithm: unknown): buffer;
};

function encodingService(): EncodingServiceShape {
	return (game as unknown as { GetService(name: string): EncodingServiceShape }).GetService("EncodingService");
}

/**
 * Base64 by the engine, which takes a few milliseconds for a frame; the loop
 * below takes a few hundred, and stays for a Studio whose service refuses.
 */
function encodeBase64(buf: buffer): string {
	const [ok, encoded] = pcall(() => buffer.tostring(encodingService().Base64Encode(buf)));
	if (ok && typeIs(encoded, "string") && encoded.size() >= buffer.len(buf)) return encoded;
	return encodeBase64Slow(buf);
}

/**
 * The pixels packed with zstd, when the bridge said it reads zstd from this
 * DataModel (`rt.packing`, set by each dispatch once the bridge has checked
 * the service). A frame is megabytes of pixels, and packed it crosses the MCP
 * in a third of the calls.
 */
function packPixels(pixels: buffer): buffer | undefined {
	const runtime = (_G as { __TesselRuntime?: { packing?: unknown } }).__TesselRuntime;
	if (runtime === undefined || runtime.packing !== "zstd") return undefined;
	const [ok, packed] = pcall(() => {
		const compression = (Enum as unknown as { CompressionAlgorithm: { Zstd: unknown } }).CompressionAlgorithm;
		return encodingService().CompressBuffer(pixels, compression.Zstd);
	});
	if (!ok || !typeIs(packed, "buffer") || buffer.len(packed) === 0 || buffer.len(packed) >= buffer.len(pixels)) return undefined;
	return packed;
}

function encodeBase64Slow(buf: buffer): string {
	const len = buffer.len(buf);
	const fullTriples = math.floor(len / 3);
	const remaining = len - fullTriples * 3;
	const outLen = (fullTriples + (remaining > 0 ? 1 : 0)) * 4;
	const out = buffer.create(outLen);

	let si = 0;
	let di = 0;

	for (let t = 0; t < fullTriples; t++) {
		const b0 = buffer.readu8(buf, si);
		const b1 = buffer.readu8(buf, si + 1);
		const b2 = buffer.readu8(buf, si + 2);

		buffer.writeu8(out, di, B64[bit32.rshift(b0, 2)]);
		buffer.writeu8(out, di + 1, B64[bit32.bor(bit32.lshift(bit32.band(b0, 3), 4), bit32.rshift(b1, 4))]);
		buffer.writeu8(out, di + 2, B64[bit32.bor(bit32.lshift(bit32.band(b1, 15), 2), bit32.rshift(b2, 6))]);
		buffer.writeu8(out, di + 3, B64[bit32.band(b2, 63)]);

		si += 3;
		di += 4;
	}

	if (remaining === 2) {
		const b0 = buffer.readu8(buf, si);
		const b1 = buffer.readu8(buf, si + 1);
		buffer.writeu8(out, di, B64[bit32.rshift(b0, 2)]);
		buffer.writeu8(out, di + 1, B64[bit32.bor(bit32.lshift(bit32.band(b0, 3), 4), bit32.rshift(b1, 4))]);
		buffer.writeu8(out, di + 2, B64[bit32.lshift(bit32.band(b1, 15), 2)]);
		buffer.writeu8(out, di + 3, PAD_BYTE);
	} else if (remaining === 1) {
		const b0 = buffer.readu8(buf, si);
		buffer.writeu8(out, di, B64[bit32.rshift(b0, 2)]);
		buffer.writeu8(out, di + 1, B64[bit32.lshift(bit32.band(b0, 3), 4)]);
		buffer.writeu8(out, di + 2, PAD_BYTE);
		buffer.writeu8(out, di + 3, PAD_BYTE);
	}

	return buffer.tostring(out);
}

function readPixelsTiled(img: EditableImage, w: number, h: number): buffer {
	const BYTES_PER_PIXEL = 4;
	const fullBuf = buffer.create(w * h * BYTES_PER_PIXEL);
	const fullRowBytes = w * BYTES_PER_PIXEL;

	for (let ty = 0; ty < h; ty += MAX_TILE_SIZE) {
		const tileH = math.min(MAX_TILE_SIZE, h - ty);
		for (let tx = 0; tx < w; tx += MAX_TILE_SIZE) {
			const tileW = math.min(MAX_TILE_SIZE, w - tx);
			const tileBuf = img.ReadPixelsBuffer(new Vector2(tx, ty), new Vector2(tileW, tileH));
			const tileRowBytes = tileW * BYTES_PER_PIXEL;
			for (let row = 0; row < tileH; row++) {
				buffer.copy(fullBuf, (ty + row) * fullRowBytes + tx * BYTES_PER_PIXEL, tileBuf, row * tileRowBytes, tileRowBytes);
			}
		}
	}
	return fullBuf;
}

// Triggers CaptureService:CaptureScreenshot and waits for the temporary
// content id. Works in any DM, including the play CLIENT (where reading the
// pixels back is blocked, but capturing is not). The returned rbxtemp:// id is
// a process-scoped handle: it can be dereferenced from a DIFFERENT, more
// privileged DM of the same Studio process (the edit DM in a solo playtest) —
// see captureRead. A Server & Clients window is another process.
function doCaptureScreenshot(): { contentId: string } | { error: string } {
	// Fast-fail with a clear reason if the window isn't rendering — otherwise
	// CaptureScreenshot's callback never fires and we'd block for the full 10s.
	const notRendering = RenderMonitor.notRenderingReason();
	if (notRendering !== undefined) return { error: notRendering };

	let contentId: string | undefined;

	CaptureService.CaptureScreenshot((id: string) => {
		contentId = id;
	});

	const startTime = tick();
	while (contentId === undefined) {
		if (tick() - startTime > 10) {
			return {
				error: "Screenshot capture timed out (CaptureScreenshot callback never fired). The Studio window is likely minimized or occluded — restore it so the viewport renders. (Known Roblox bug: capture can also fail if the viewport renders a solid color.)",
			};
		}
		// A frame at a time: the callback comes with one of the next frames, and a tenth of a second
		// between looks made every capture wait that long for an id it already had.
		task.wait();
	}

	return { contentId };
}

/** The model image limits a request names (maxEdge, maxPixels), or undefined when it names none. */
type ImageLimits = { maxEdge: number; maxPixels: number };

function imageLimits(requestData: Record<string, unknown> | undefined): ImageLimits | undefined {
	const maxEdge = requestData?.maxEdge;
	const maxPixels = requestData?.maxPixels;
	if (!typeIs(maxEdge, "number") || !typeIs(maxPixels, "number") || maxEdge < 1 || maxPixels < 1) return undefined;
	return { maxEdge, maxPixels };
}

// Promotes a CaptureScreenshot content id into an EditableImage and reads its
// RGBA pixels. MUST run in the edit/plugin context: the running game VM lacks
// the privilege to create an EditableImage from a temporary texture id (errors
// "cannot currently create editable image from temporary texture id"), while
// the edit DM can — even for an id captured in the play client DM.
function readContentToBase64(contentId: string, limits?: ImageLimits): unknown {
	const [editableOk, editableResult] = pcall(() => {
		return AssetService.CreateEditableImageAsync(Content.fromUri(contentId));
	});

	if (!editableOk) {
		const reason = tostring(editableResult);
		// A texture that does not load is no setting: in a Server & Clients test each window is a Studio process of
		// its own, and an rbxtemp:// id loads only in the process that captured it.
		const [notLoaded] = string.find(reason, "Failed to load texture", 1, true);
		if (notLoaded !== undefined) {
			return {
				error: `Studio could not load the screenshot texture ${contentId} in this window (${reason}). In a Server & Clients test each window is a Studio process of its own, and a capture id loads only in the process that took it, so the Edit window cannot read a test client's capture. Capture a test client through Studio's built-in MCP (screen_capture on that window).`,
			};
		}
		return {
			error: `Failed to create EditableImage from screenshot. Enable EditableImage API: Game Settings > Security > 'Allow Mesh / Image APIs'. (${reason})`,
		};
	}

	let sourceImage = editableResult as EditableImage;
	const imgSize = sourceImage.Size;
	const nativeW = math.floor(imgSize.X);
	const nativeH = math.floor(imgSize.Y);
	let w = nativeW;
	let h = nativeH;

	if (nativeW * nativeH * 4 > MAX_RAW_PIXEL_BYTES) {
		const scale = math.min(
			math.sqrt(MAX_RAW_PIXEL_BYTES / (nativeW * nativeH * 4)),
			MAX_CREATED_IMAGE_DIM / math.max(nativeW, nativeH),
		);
		w = math.max(1, math.floor(nativeW * scale));
		h = math.max(1, math.floor(nativeH * scale));
		const [scaleOk, scaledResult] = pcall(() => {
			const target = AssetService.CreateEditableImage({ Size: new Vector2(w, h) });
			target.DrawImageTransformed(new Vector2(0, 0), new Vector2(w / nativeW, h / nativeH), 0, sourceImage, {
				CombineType: Enum.ImageCombineType.AlphaBlend,
				SamplingMode: Enum.ResamplerMode.Default,
				PivotPoint: new Vector2(0, 0),
			});
			return target;
		});
		sourceImage.Destroy();
		if (!scaleOk) {
			return {
				error: `Screenshot is ${nativeW}x${nativeH} (too large to transfer raw) and downscaling failed: ${tostring(scaledResult)}`,
			};
		}
		sourceImage = scaledResult as EditableImage;
	}

	const [readOk, pixelBuffer] = pcall(() => {
		return readPixelsTiled(sourceImage, w, h);
	});

	sourceImage.Destroy();

	if (!readOk) {
		return { error: `Failed to read pixel data: ${tostring(pixelBuffer)}` };
	}

	// Shrunk here to what the model takes, as node would: a third of the raw pixels crosses the MCP.
	let pixels = pixelBuffer as buffer;
	const fitted = limits === undefined ? undefined : fittedSize(w, h, limits.maxEdge, limits.maxPixels);
	if (fitted !== undefined) {
		pixels = boxDownscale(pixels, w, h, fitted[0], fitted[1]);
		w = fitted[0];
		h = fitted[1];
	}

	const packed = packPixels(pixels);
	if (packed !== undefined) {
		return { success: true, width: w, height: h, data: encodeBase64(packed), encoding: "zstd", nativeWidth: nativeW, nativeHeight: nativeH };
	}
	return { success: true, width: w, height: h, data: encodeBase64(pixels), nativeWidth: nativeW, nativeHeight: nativeH };
}

// Edit-mode single shot: capture and read back in the same (edit) context.
function captureScreenshotData(limits?: ImageLimits): unknown {
	const cap = doCaptureScreenshot();
	if ("error" in cap) return cap;
	return readContentToBase64(cap.contentId, limits);
}

function captureScreenshot(requestData?: Record<string, unknown>): unknown {
	return captureScreenshotData(imageLimits(requestData));
}

// Play-mode step 1 (run on the CLIENT): capture only, return the temp id.
function captureBegin(): unknown {
	return doCaptureScreenshot();
}

// Play-mode step 2 (run on EDIT): read pixels from a temp id captured elsewhere.
function captureRead(requestData: Record<string, unknown>): unknown {
	const contentId = requestData.contentId as string | undefined;
	if (!contentId) return { error: "contentId is required" };
	return readContentToBase64(contentId, imageLimits(requestData));
}

export = {
	captureScreenshotData,
	captureScreenshot,
	captureBegin,
	captureRead,
};
