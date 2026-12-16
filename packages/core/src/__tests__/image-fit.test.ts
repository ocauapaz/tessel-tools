import { downscaleRgba, fitImageForModels, MAX_MODEL_IMAGE_EDGE, MAX_MODEL_IMAGE_PIXELS } from '../image-fit.js';

describe('fitting a capture to what a model sees', () => {
  test('an image a model takes as it is stays untouched', () => {
    const rgba = Buffer.alloc(1280 * 720 * 4, 7);
    const fitted = fitImageForModels(rgba, 1280, 720);
    // toBe, not toEqual on the whole result: a deep compare walks all 3.7 MB byte by byte.
    expect(fitted.rgba).toBe(rgba);
    expect({ width: fitted.width, height: fitted.height }).toEqual({ width: 1280, height: 720 });
    expect(Object.keys(fitted).sort()).toEqual(['height', 'rgba', 'width']);
  });

  // A model resizes a larger image itself, so coordinates read off the image
  // it was sent no longer match the pixels it saw, and every byte past this
  // size is uploaded again on every request for nothing.
  test.each([[1920, 1080], [2560, 1440], [3840, 2160], [1000, 3000]])('a %ix%i capture shrinks inside the model bounds, keeping its shape', (width, height) => {
    const fitted = fitImageForModels(Buffer.alloc(width * height * 4), width, height);
    expect(Math.max(fitted.width, fitted.height)).toBeLessThanOrEqual(MAX_MODEL_IMAGE_EDGE);
    expect(fitted.width * fitted.height).toBeLessThanOrEqual(MAX_MODEL_IMAGE_PIXELS);
    // No smaller than the tighter of the two bounds asks for.
    expect(Math.max(fitted.width, fitted.height) >= MAX_MODEL_IMAGE_EDGE - 1 || fitted.width * fitted.height > MAX_MODEL_IMAGE_PIXELS * 0.99).toBe(true);
    expect(Math.abs(fitted.width / fitted.height - width / height)).toBeLessThan(0.01);
    expect(fitted.rgba.length).toBe(fitted.width * fitted.height * 4);
  });

  test('each smaller pixel is the average of the pixels it covers', () => {
    // 4x2: a black left half and a white right half, the top row half transparent.
    const rgba = Buffer.from([
      0, 0, 0, 128, 0, 0, 0, 128, 255, 255, 255, 128, 255, 255, 255, 128,
      0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 255,
    ]);
    expect([...downscaleRgba(rgba, 4, 2, 2, 1)]).toEqual([0, 0, 0, 192, 255, 255, 255, 192]);
  });
});
