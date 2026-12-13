import { describe, expect, it } from 'vitest';
import { ByteLruCache, hashCacheKey, utf16Bytes } from './byteLruCache';
import { registerMemoryTrimmer, trimRegisteredCaches } from './memoryPressure';

describe('ByteLruCache & hashCacheKey', () => {
  it('enforces strict maxBytes budget and evicts least-recently-used entries', () => {
    const cache = new ByteLruCache<string>({
      maxBytes: 600,
      maxEntries: 50,
      sizeOf: utf16Bytes,
    });

    cache.set('k1', 'a'.repeat(100)); // ~268 bytes
    cache.set('k2', 'b'.repeat(100)); // ~268 bytes (total ~536)
    expect(cache.size).toBe(2);

    // Promote k1 so k2 becomes oldest.
    expect(cache.get('k1')).toBe('a'.repeat(100));

    // Adding k3 exceeds 600 bytes -> evicts k2, keeps k1.
    cache.set('k3', 'c'.repeat(100));
    expect(cache.get('k2')).toBeUndefined();
    expect(cache.get('k1')).toBe('a'.repeat(100));
    expect(cache.get('k3')).toBe('c'.repeat(100));
    expect(cache.bytes).toBeLessThanOrEqual(600);
  });

  it('ignores single oversized entries without wiping existing items', () => {
    const cache = new ByteLruCache<string>({
      maxBytes: 400,
      maxEntries: 10,
      sizeOf: utf16Bytes,
    });

    cache.set('small', 'hello');
    cache.set('huge', 'x'.repeat(1000)); // 2000+ bytes > 400
    expect(cache.get('small')).toBe('hello');
    expect(cache.get('huge')).toBeUndefined();
  });

  it('trims memory down to target ratio via memoryPressure registry', () => {
    const cache = new ByteLruCache<string>({
      maxBytes: 2_000,
      maxEntries: 20,
      sizeOf: utf16Bytes,
    });
    for (let i = 0; i < 6; i++) {
      cache.set(`k${i}`, 'v'.repeat(100));
    }
    expect(cache.bytes).toBeGreaterThan(1_000);

    const unregister = registerMemoryTrimmer((ratio) => cache.trimToRatio(ratio));
    trimRegisteredCaches(0.25);
    unregister();

    expect(cache.bytes).toBeLessThanOrEqual(500);
  });

  it('compacts long keys to ~64 chars while distinguishing single-char edits', () => {
    const base = 'const x = 1;\n'.repeat(2_000); // 26,000 chars
    const edited = `${base.slice(0, 12_000)}2${base.slice(12_001)}`;
    const k1 = hashCacheKey('ts', base);
    const k2 = hashCacheKey('ts', edited);

    expect(k1.length).toBeLessThan(96);
    expect(k2.length).toBeLessThan(96);
    expect(k1).not.toBe(k2);
    expect(hashCacheKey('ts', base)).toBe(k1);
  });
});
