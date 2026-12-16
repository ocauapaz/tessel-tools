/**
 * A bounded map whose entries expire, for public lookups that repeat in a
 * session (a Creator Store search, an asset's details or thumbnail, the
 * universe of a place). Each read and write is O(1): a `Map` keeps insertion
 * order, so a hit moves its entry to the end and the oldest read goes first.
 *
 * Only a value the caller says to keep is kept, and a load that throws keeps
 * nothing, so a failure is asked again on the next call.
 */

export interface TtlCache<V> {
  /** The kept value for `key`, else what `load` gives, kept when `keep` accepts it. */
  get(key: string, load: () => Promise<V>, keep?: (value: V) => boolean): Promise<V>;
}

export interface TtlCacheOptions {
  ttlMs: number;
  maxEntries: number;
  now?: () => number;
}

export function createTtlCache<V>(options: TtlCacheOptions): TtlCache<V> {
  const now = options.now ?? Date.now;
  const entries = new Map<string, { value: V; expiresAt: number }>();
  return {
    async get(key, load, keep = () => true) {
      const hit = entries.get(key);
      if (hit !== undefined) {
        entries.delete(key);
        if (hit.expiresAt > now()) {
          entries.set(key, hit);
          return hit.value;
        }
      }
      // ponytail: two misses for one key at the same time both load; share the promise if that ever costs.
      const value = await load();
      if (keep(value)) {
        entries.set(key, { value, expiresAt: now() + options.ttlMs });
        if (entries.size > options.maxEntries) entries.delete(entries.keys().next().value as string);
      }
      return value;
    },
  };
}
