import { drawText } from '../animation/contact-sheet.js';
import type { DecodedRgbaImage } from '../image-decode.js';
import { rgbaToPng } from '../png-encoder.js';

/**
 * search_catalog's thumbnails as one image: each result in a square cell,
 * numbered as its line in the answer, so the model picks hair and clothing by
 * looking once instead of opening twenty thumbnails. A thumbnail that is not
 * ready (still Pending, or a bundle) is a grey cell that keeps its number.
 */

export const THUMBNAIL_CELL = 150;
const PENDING_GREY = [70, 70, 70] as const;
const LABEL_SCALE = 3;

export function thumbnailGrid(cells: readonly (DecodedRgbaImage | undefined)[], columns: number): Buffer {
  const rows = Math.max(1, Math.ceil(cells.length / columns));
  const width = columns * THUMBNAIL_CELL;
  const height = rows * THUMBNAIL_CELL;
  const rgba = Buffer.alloc(width * height * 4);

  cells.forEach((cell, index) => {
    const x0 = (index % columns) * THUMBNAIL_CELL;
    const y0 = Math.floor(index / columns) * THUMBNAIL_CELL;
    for (let y = 0; y < THUMBNAIL_CELL; y += 1) {
      for (let x = 0; x < THUMBNAIL_CELL; x += 1) {
        const out = ((y0 + y) * width + x0 + x) * 4;
        if (cell === undefined) {
          rgba[out] = PENDING_GREY[0];
          rgba[out + 1] = PENDING_GREY[1];
          rgba[out + 2] = PENDING_GREY[2];
          rgba[out + 3] = 255;
          continue;
        }
        // Nearest neighbour, over white where the thumbnail is transparent.
        const sx = Math.min(cell.width - 1, Math.floor((x * cell.width) / THUMBNAIL_CELL));
        const sy = Math.min(cell.height - 1, Math.floor((y * cell.height) / THUMBNAIL_CELL));
        const source = (sy * cell.width + sx) * 4;
        const alpha = cell.rgba[source + 3] / 255;
        for (let channel = 0; channel < 3; channel += 1) {
          rgba[out + channel] = Math.round(cell.rgba[source + channel] * alpha + 255 * (1 - alpha));
        }
        rgba[out + 3] = 255;
      }
    }

    // The number on a black tag in the corner.
    const label = String(index + 1);
    const tagWidth = label.length * 4 * LABEL_SCALE + 2 * LABEL_SCALE;
    const tagHeight = 7 * LABEL_SCALE;
    for (let y = 0; y < tagHeight; y += 1) {
      for (let x = 0; x < tagWidth; x += 1) {
        const out = ((y0 + y) * width + x0 + x) * 4;
        rgba[out] = 0;
        rgba[out + 1] = 0;
        rgba[out + 2] = 0;
        rgba[out + 3] = 255;
      }
    }
    drawText(rgba, width, height, x0 + LABEL_SCALE, y0 + LABEL_SCALE, label, [255, 255, 255], LABEL_SCALE);
  });

  return rgbaToPng(rgba, width, height);
}
