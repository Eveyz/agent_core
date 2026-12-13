/**
 * Compact 64-bit hash key builder + strictly byte-budgeted LRU cache.
 *
 * Replaces entry-count-only `Map` caches that pinned full 32-40 KB source
 * strings as keys and allowed peak heap growth of 50-120+ MB per cache.
 */

const INLINE_KEY_MAX_LEN = 96;

/**
 * Produces a compact, collision-resistant cache key for arbitrarily large text.
 * Short strings (<= 96 chars) stay verbatim; longer strings collapse to
 * `<prefix>:<len>:<h1>_<h2>:<head12>:<tail12>` (~64 bytes instead of 32+ KB).
 */
export function hashCacheKey(prefix: string, content: string): string {
  const len = content.length;
  if (len <= INLINE_KEY_MAX_LEN) {
    return `${prefix}\0${content}`;
  }

  // Dual independent 32-bit FNV-1a / Murmur-style avalanche hashes over UTF-16 units.
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < len; i++) {
    const c = content.charCodeAt(i);
    h1 ^= c;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= c + ((i & 0xff) << 16);
    h2 = Math.imul(h2, 0x85ebca6b);
    h2 ^= h2 >>> 13;
  }
  h1 ^= h1 >>> 16;
  h1 = Math.imul(h1, 0x7feb352d);
  h1 ^= h1 >>> 15;

  h2 = Math.imul(h2, 0xc2b2ae35);
  h2 ^= h2 >>> 16;

  const head = content.slice(0, 12);
  const tail = content.slice(len - 12);
  return `${prefix}\0${len}:${(h1 >>> 0).toString(36)}_${(h2 >>> 0).toString(36)}:${head}:${tail}`;
}

export function utf16Bytes(str: string): number {
  return str.length * 2;
}

export interface ByteLruCacheOptions<V> {
  maxBytes: number;
  maxEntries: number;
  sizeOf: (value: V) => number;
}

interface CacheSlot<V> {
  value: V;
  bytes: number;
}

export class ByteLruCache<V> {
  private readonly map = new Map<string, CacheSlot<V>>();
  private readonly maxBytes: number;
  private readonly maxEntries: number;
  private readonly sizeOf: (value: V) => number;
  private currentBytes = 0;

  constructor(options: ByteLruCacheOptions<V>) {
    this.maxBytes = Math.max(1, options.maxBytes);
    this.maxEntries = Math.max(1, options.maxEntries);
    this.sizeOf = options.sizeOf;
  }

  get(key: string): V | undefined {
    const slot = this.map.get(key);
    if (!slot) return undefined;
    // Refresh recency for LRU eviction.
    this.map.delete(key);
    this.map.set(key, slot);
    return slot.value;
  }

  set(key: string, value: V): void {
    const entryBytes = Math.max(1, this.sizeOf(value)) + utf16Bytes(key) + 64;
    // Never evict the entire cache for a single oversized item.
    if (entryBytes > this.maxBytes) {
      return;
    }

    const existing = this.map.get(key);
    if (existing) {
      this.currentBytes -= existing.bytes;
      this.map.delete(key);
    }

    while (
      this.map.size >= this.maxEntries ||
      this.currentBytes + entryBytes > this.maxBytes
    ) {
      const oldest = this.map.entries().next().value as [string, CacheSlot<V>] | undefined;
      if (!oldest) break;
      this.map.delete(oldest[0]);
      this.currentBytes -= oldest[1].bytes;
    }

    this.map.set(key, { value, bytes: entryBytes });
    this.currentBytes += entryBytes;
  }

  /**
   * Shrinks cache to at most `ratio` of `maxBytes` (e.g. 0.25 when app is backgrounded).
   */
  trimToRatio(ratio: number): void {
    const clamped = Math.max(0, Math.min(1, ratio));
    if (clamped === 0) {
      this.clear();
      return;
    }
    const targetBytes = Math.floor(this.maxBytes * clamped);
    const targetEntries = Math.max(1, Math.floor(this.maxEntries * clamped));
    while (this.map.size > targetEntries || this.currentBytes > targetBytes) {
      const oldest = this.map.entries().next().value as [string, CacheSlot<V>] | undefined;
      if (!oldest) break;
      this.map.delete(oldest[0]);
      this.currentBytes -= oldest[1].bytes;
    }
  }

  clear(): void {
    this.map.clear();
    this.currentBytes = 0;
  }

  get size(): number {
    return this.map.size;
  }

  get bytes(): number {
    return this.currentBytes;
  }

  stats(): { entries: number; bytes: number; maxBytes: number } {
    return {
      entries: this.map.size,
      bytes: this.currentBytes,
      maxBytes: this.maxBytes,
    };
  }
}
