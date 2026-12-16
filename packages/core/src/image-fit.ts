/**
 * The largest image a model takes as it is. Claude scales down an image whose
 * long edge passes 1568 px or whose area passes about 1.15 megapixels, so a
 * larger screenshot costs no fewer tokens, its coordinates stop matching the
 * pixels the model saw, and its extra bytes are uploaded again on every request
 * of the conversation. OpenAI's models fit their own tiles inside the same size.
 */
export const MAX_MODEL_IMAGE_EDGE = 1568;
export const MAX_MODEL_IMAGE_PIXELS = 1_150_000;

export type RgbaImage = { rgba: Buffer; width: number; height: number };

/** The image unchanged when a model takes it as it is, else shrunk to fit, keeping its shape. */
export function fitImageForModels(rgba: Buffer, width: number, height: number): RgbaImage {
  const scale = Math.min(1, MAX_MODEL_IMAGE_EDGE / Math.max(width, height), Math.sqrt(MAX_MODEL_IMAGE_PIXELS / (width * height)));
  if (scale >= 1) return { rgba, width, height };
  const fittedWidth = Math.max(1, Math.floor(width * scale));
  const fittedHeight = Math.max(1, Math.floor(height * scale));
  return { rgba: downscaleRgba(rgba, width, height, fittedWidth, fittedHeight), width: fittedWidth, height: fittedHeight };
}

/**
 * Shrink RGBA pixels by averaging each block of source pixels a target pixel
 * covers, which keeps thin UI text legible where sampling one pixel would drop
 * strokes. Runs once per screenshot over every source pixel, so it is a plain
 * loop over the buffers.
 */
export function downscaleRgba(rgba: Buffer, width: number, height: number, targetWidth: number, targetHeight: number): Buffer {
  const out = Buffer.alloc(targetWidth * targetHeight * 4);
  for (let y = 0; y < targetHeight; y++) {
    const top = Math.floor((y * height) / targetHeight);
    const bottom = Math.max(top + 1, Math.floor(((y + 1) * height) / targetHeight));
    for (let x = 0; x < targetWidth; x++) {
      const left = Math.floor((x * width) / targetWidth);
      const right = Math.max(left + 1, Math.floor(((x + 1) * width) / targetWidth));
      let r = 0;
      let g = 0;
      let b = 0;
      let a = 0;
      for (let row = top; row < bottom; row++) {
        for (let i = (row * width + left) * 4, end = (row * width + right) * 4; i < end; i += 4) {
          r += rgba[i];
          g += rgba[i + 1];
          b += rgba[i + 2];
          a += rgba[i + 3];
        }
      }
      const count = (bottom - top) * (right - left);
      const at = (y * targetWidth + x) * 4;
      out[at] = Math.round(r / count);
      out[at + 1] = Math.round(g / count);
      out[at + 2] = Math.round(b / count);
      out[at + 3] = Math.round(a / count);
    }
  }
  return out;
}
