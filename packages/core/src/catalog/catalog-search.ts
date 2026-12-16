/**
 * The avatar catalog's public search (catalog.roblox.com, no key), for
 * search_catalog: the request, the answer, and a hint of the rig each item is
 * made for.
 *
 * The catalog takes a category only as a Category and Subcategory pair, and
 * refuses most pairs ("Category subcategory selection not supported", seen
 * 2026-10-29 for hair, heads, layered shirts and pants, and bundles). The pairs
 * it took are asked for; every other category searches by keyword alone and
 * keeps the asset types it names.
 */

export type CatalogCategory =
  | 'hair' | 'head' | 'face' | 'front' | 'back' | 'shoulder' | 'waist' | 'neck'
  | 'jacket' | 'shirt' | 'pants' | 'layered' | 'classicShirt' | 'classicPants' | 'bundle';

export const CATALOG_CATEGORIES: readonly CatalogCategory[] = [
  'hair', 'head', 'face', 'front', 'back', 'shoulder', 'waist', 'neck',
  'jacket', 'shirt', 'pants', 'layered', 'classicShirt', 'classicPants', 'bundle',
];

export type RigHint = 'R6' | 'R15' | 'any';

export type CatalogItem = {
  id: number;
  itemType: 'Asset' | 'Bundle';
  assetType?: number;
  name: string;
  creator: string;
  price: number | null;
  rig: RigHint;
};

export type CatalogQuery = {
  query: string;
  category?: CatalogCategory;
  creator?: string;
  maxResults?: number;
  sort?: 'relevance' | 'bestselling';
};

export const MAX_CATALOG_RESULTS = 30;
export const DEFAULT_CATALOG_RESULTS = 20;

/** The pairs the catalog accepted on 2026-10-29. */
const SUBCATEGORY: Partial<Record<CatalogCategory, [string, string]>> = {
  face: ['Accessories', 'FaceAccessories'],
  neck: ['Accessories', 'NeckAccessories'],
  shoulder: ['Accessories', 'ShoulderAccessories'],
  front: ['Accessories', 'FrontAccessories'],
  back: ['Accessories', 'BackAccessories'],
  waist: ['Accessories', 'WaistAccessories'],
  jacket: ['Clothing', 'Jackets'],
  classicShirt: ['Clothing', 'ClassicShirts'],
  classicPants: ['Clothing', 'ClassicPants'],
};

/** What the other categories keep from a keyword search, by asset type; a bundle by item type. */
const KEPT_TYPES: Partial<Record<CatalogCategory, readonly number[]>> = {
  hair: [41],
  head: [17, 79],
  shirt: [64, 65, 67, 68],
  pants: [66, 69, 72],
  layered: [64, 65, 66, 67, 68, 69, 70, 71, 72],
};

/** Layered clothing, which deforms with an R15 body. */
const LAYERED_TYPES = new Set([64, 65, 66, 67, 68, 69, 70, 71, 72]);

export const ASSET_TYPE_NAMES: Readonly<Record<number, string>> = {
  2: 'T-Shirt', 8: 'Hat', 11: 'Shirt', 12: 'Pants', 17: 'Head', 18: 'Face', 41: 'Hair',
  42: 'Face Accessory', 43: 'Neck Accessory', 44: 'Shoulder Accessory', 45: 'Front Accessory',
  46: 'Back Accessory', 47: 'Waist Accessory', 57: 'Ear Accessory', 58: 'Eye Accessory',
  64: 'T-Shirt Accessory', 65: 'Shirt Accessory', 66: 'Pants Accessory', 67: 'Jacket', 68: 'Sweater',
  69: 'Shorts', 70: 'Left Shoe', 71: 'Right Shoe', 72: 'Dress / Skirt', 79: 'Dynamic Head',
};

const hasWord = (name: string, word: string) => new RegExp(`(^|[^A-Za-z0-9])${word}([^A-Za-z0-9]|$)`).test(name);

export function rigHint(name: string, assetType: number | undefined): RigHint {
  if (hasWord(name, 'R6')) return 'R6';
  if ((assetType !== undefined && LAYERED_TYPES.has(assetType)) || hasWord(name, 'R15')) return 'R15';
  return 'any';
}

/** Whether a category is filtered after the search rather than asked of the catalog. */
export function filteredCategory(category: CatalogCategory | undefined): boolean {
  return category !== undefined && SUBCATEGORY[category] === undefined;
}

export function catalogSearchUrl(q: CatalogQuery): string {
  const maxResults = q.maxResults ?? DEFAULT_CATALOG_RESULTS;
  if (!Number.isInteger(maxResults) || maxResults < 1 || maxResults > MAX_CATALOG_RESULTS) {
    throw new Error(`maxResults must be 1 to ${MAX_CATALOG_RESULTS}`);
  }
  const url = new URL('https://catalog.roblox.com/v1/search/items/details');
  url.searchParams.set('Keyword', q.query);
  const pair = q.category === undefined ? undefined : SUBCATEGORY[q.category];
  if (pair) {
    url.searchParams.set('Category', pair[0]);
    url.searchParams.set('Subcategory', pair[1]);
  }
  if (q.creator) url.searchParams.set('CreatorName', q.creator);
  if (q.sort === 'bestselling') url.searchParams.set('SortType', '2');
  // The catalog takes only 10, 28 or 30; the answer is cut to maxResults.
  url.searchParams.set('Limit', filteredCategory(q.category) ? '30' : maxResults <= 10 ? '10' : maxResults <= 28 ? '28' : '30');
  return url.toString();
}

export function parseCatalogSearch(json: unknown): CatalogItem[] {
  const data = (json as { data?: unknown })?.data;
  if (!Array.isArray(data)) return [];
  return data.flatMap((entry): CatalogItem[] => {
    const item = entry as Record<string, unknown>;
    const id = item.id;
    if (!Number.isSafeInteger(id) || (id as number) <= 0) return [];
    const itemType = item.itemType === 'Bundle' ? 'Bundle' : 'Asset';
    const assetType = typeof item.assetType === 'number' ? item.assetType : undefined;
    const name = typeof item.name === 'string' ? item.name.trim() : '';
    const price = typeof item.price === 'number' ? item.price : typeof item.lowestPrice === 'number' ? item.lowestPrice : null;
    return [{
      id: id as number,
      itemType,
      ...(assetType === undefined ? {} : { assetType }),
      name,
      creator: typeof item.creatorName === 'string' ? item.creatorName : '',
      price,
      rig: rigHint(name, assetType),
    }];
  });
}

/** The items a category keeps, cut to maxResults. */
export function keepCategory(items: readonly CatalogItem[], q: CatalogQuery): CatalogItem[] {
  const kept = q.category === 'bundle'
    ? items.filter((item) => item.itemType === 'Bundle')
    : q.category !== undefined && KEPT_TYPES[q.category]
      ? items.filter((item) => item.assetType !== undefined && KEPT_TYPES[q.category!]!.includes(item.assetType))
      : [...items];
  return kept.slice(0, q.maxResults ?? DEFAULT_CATALOG_RESULTS);
}

export function catalogTypeName(item: CatalogItem): string {
  if (item.itemType === 'Bundle') return 'Bundle';
  return item.assetType === undefined ? 'Asset' : ASSET_TYPE_NAMES[item.assetType] ?? `Asset type ${item.assetType}`;
}

/** One line of the answer: `<n>. <id> <type> "<name>" by <creator>, <price|offsale>, rig <hint>`. */
export function catalogLine(item: CatalogItem, index: number): string {
  const price = item.price === null ? 'offsale' : `${item.price} Robux`;
  return `${index + 1}. ${item.id} ${catalogTypeName(item)} "${item.name}" by ${item.creator || 'unknown'}, ${price}, rig ${item.rig}`;
}
