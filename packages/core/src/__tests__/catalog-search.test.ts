import * as fs from 'fs';
import * as path from 'path';
import { BridgeService } from '../bridge-service.js';
import { catalogSearchUrl, parseCatalogSearch, rigHint } from '../catalog/catalog-search.js';
import { THUMBNAIL_CELL, thumbnailGrid } from '../catalog/thumbnail-grid.js';
import { decodePngToRgba } from '../image-decode.js';
import { RobloxStudioTools } from '../tools/index.js';

const fixture = () => JSON.parse(fs.readFileSync(path.join(__dirname, 'fixtures/catalog-search-itadori.json'), 'utf8'));

describe('rigHint', () => {
  test('an R6 shell is R6', () => expect(rigHint('(L) Yuji Itadori Arm R6 V3.2', 44)).toBe('R6'));
  test('an R15 jacket is R15', () => expect(rigHint('(R15) Yuji Itadori Arms V3.1', 67)).toBe('R15'));
  test('hair is any', () => expect(rigHint('Sukuna Hair', 41)).toBe('any'));
  test('a layered type is R15 whatever its name', () => expect(rigHint('Gojo pants', 66)).toBe('R15'));
  test('R6 inside a word is not R6', () => expect(rigHint('HR6000 visor', 42)).toBe('any'));
});

describe('parseCatalogSearch', () => {
  test('reads the recorded Itadori search', () => {
    const items = parseCatalogSearch(fixture());
    expect(items).toHaveLength(10);
    expect(items[0]).toEqual({
      id: 117250992956665, itemType: 'Asset', assetType: 65, name: 'Yuji Itadori', creator: 'Manga Infinite', price: 115, rig: 'R15',
    });
  });

  test('an answer with no data is no items', () => expect(parseCatalogSearch({ errors: [] })).toEqual([]));
});

describe('catalogSearchUrl', () => {
  const params = (url: string) => new URL(url).searchParams;

  test('a jacket search asks the catalog for Jackets', () => {
    const query = params(catalogSearchUrl({ query: 'Itadori', category: 'jacket' }));
    expect(query.get('Category')).toBe('Clothing');
    expect(query.get('Subcategory')).toBe('Jackets');
    expect(query.get('Keyword')).toBe('Itadori');
  });

  test('hair is filtered after the search, so the request names no category', () => {
    const query = params(catalogSearchUrl({ query: 'Gojo', category: 'hair' }));
    expect(query.get('Category')).toBeNull();
    expect(query.get('Limit')).toBe('30');
  });

  test('bestselling sorts by sales', () => {
    expect(params(catalogSearchUrl({ query: 'Gojo', sort: 'bestselling' })).get('SortType')).toBe('2');
  });

  test('a creator is passed by name', () => {
    expect(params(catalogSearchUrl({ query: 'Itadori', creator: 'Noctyxia Cospaly' })).get('CreatorName')).toBe('Noctyxia Cospaly');
  });

  test('more than 30 results is refused', () => {
    expect(() => catalogSearchUrl({ query: 'Gojo', maxResults: 31 })).toThrow('maxResults must be 1 to 30');
  });
});

describe('thumbnailGrid', () => {
  const solid = (r: number, g: number, b: number, size = 20) => ({
    width: size, height: size, rgba: Buffer.from(Array.from({ length: size * size }, () => [r, g, b, 255]).flat()),
  });

  test('three cells in two columns make a two by two grid', () => {
    const image = decodePngToRgba(thumbnailGrid([solid(255, 0, 0), solid(0, 255, 0), solid(0, 0, 255)], 2));
    expect(image.width).toBe(2 * THUMBNAIL_CELL);
    expect(image.height).toBe(2 * THUMBNAIL_CELL);
    const at = (x: number, y: number) => [...image.rgba.subarray((y * image.width + x) * 4, (y * image.width + x) * 4 + 3)];
    expect(at(THUMBNAIL_CELL + THUMBNAIL_CELL / 2, THUMBNAIL_CELL / 2)).toEqual([0, 255, 0]);
  });

  test('pending thumbnail keeps its number', () => {
    const image = decodePngToRgba(thumbnailGrid([solid(255, 0, 0), undefined], 2));
    const cell = { x0: THUMBNAIL_CELL, y0: 0 };
    const pixels: number[][] = [];
    for (let y = 0; y < 24; y += 1) {
      for (let x = 0; x < 40; x += 1) {
        const index = ((cell.y0 + y) * image.width + cell.x0 + x) * 4;
        pixels.push([...image.rgba.subarray(index, index + 3)]);
      }
    }
    // A grey cell, and the white of its number in the corner.
    const centre = ((THUMBNAIL_CELL / 2) * image.width + THUMBNAIL_CELL + THUMBNAIL_CELL / 2) * 4;
    expect([...image.rgba.subarray(centre, centre + 3)]).toEqual([70, 70, 70]);
    expect(pixels.some(([r, g, b]) => r === 255 && g === 255 && b === 255)).toBe(true);
  });
});

describe('RobloxStudioTools.searchCatalog', () => {
  afterEach(() => jest.restoreAllMocks());

  test('429 becomes an error line', async () => {
    jest.spyOn(global, 'fetch').mockResolvedValue(new Response('{}', { status: 429 }));
    const tools = new RobloxStudioTools(new BridgeService());
    const result = await tools.searchCatalog({ query: 'Gojo' });
    expect(result.content[0].text).toMatch(/^The catalog refused the search \(429, too many requests\)/);
  });

  test('a search answers one line per item, filtered to the category', async () => {
    jest.spyOn(global, 'fetch').mockResolvedValue(new Response(JSON.stringify(fixture()), { status: 200 }));
    const tools = new RobloxStudioTools(new BridgeService());
    const result = await tools.searchCatalog({ query: 'Yuji Itadori', category: 'hair' });
    const lines = String(result.content[0].text).split('\n').filter((line: string) => /^\d+\. /.test(line));
    expect(lines.length).toBeGreaterThan(0);
    expect(lines.every((line: string) => line.includes(' Hair '))).toBe(true);
  });
});
