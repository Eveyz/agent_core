import { staticMapPreviewUrl, type MapFeature, type MapPlace } from './mapSources';

export type LatLng = { lat: number; lng: number };

const MAX_GEOCODE_CACHE = 200;
const cache = new Map<string, LatLng | null>();
const inFlight = new Map<string, Promise<LatLng | null>>();

function setGeocodeCache(key: string, value: LatLng | null): void {
  if (cache.has(key)) {
    cache.delete(key);
  } else if (cache.size >= MAX_GEOCODE_CACHE) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
  cache.set(key, value);
}

function cacheKey(query: string): string {
  return query.trim().toLowerCase();
}

function parsePhoton(data: unknown): LatLng | null {
  if (!data || typeof data !== 'object') return null;
  const features = (data as { features?: unknown }).features;
  if (!Array.isArray(features) || features.length === 0) return null;
  const geometry = (features[0] as { geometry?: { coordinates?: unknown } })?.geometry;
  const coords = geometry?.coordinates;
  if (!Array.isArray(coords) || coords.length < 2) return null;
  const lng = Number(coords[0]);
  const lat = Number(coords[1]);
  if (!Number.isFinite(lat) || !Number.isFinite(lng)) return null;
  return { lat, lng };
}

/** Resolve a place name/address to coordinates for map display (no Google display key). */
export async function geocodeQuery(query: string, signal?: AbortSignal): Promise<LatLng | null> {
  const key = cacheKey(query);
  if (!key) return null;
  if (cache.has(key)) {
    const hit = cache.get(key) ?? null;
    cache.delete(key);
    cache.set(key, hit);
    return hit;
  }

  // Deduplicate concurrent identical queries when no custom AbortSignal is attached.
  if (!signal) {
    const existing = inFlight.get(key);
    if (existing) return existing;
  }

  const run = (async (): Promise<LatLng | null> => {
    try {
      const photonUrl = `https://photon.komoot.io/api/?limit=1&q=${encodeURIComponent(query.trim())}`;
      const photonRes = await fetch(photonUrl, {
        headers: { Accept: 'application/json' },
        signal,
      });
      if (photonRes.ok) {
        const result = parsePhoton(await photonRes.json());
        setGeocodeCache(key, result);
        return result;
      }
      return null;
    } catch {
      // Do not permanently cache transient network/abort errors.
      return null;
    }
  })();

  if (!signal) {
    inFlight.set(key, run);
    run.finally(() => inFlight.delete(key));
  }
  return run;
}

function placeNeedsGeocode(place: MapPlace): boolean {
  return place.lat === undefined || place.lng === undefined;
}

function geocodeTextForPlace(place: MapPlace): string | undefined {
  const name = place.name?.trim();
  if (name && !/^Place\s/i.test(name)) return name;
  const address = place.address?.trim();
  if (address && !/confidence/i.test(address)) return address;
  return name || address || undefined;
}

/**
 * Fill missing lat/lng on places so Leaflet can draw pins.
 * Geocodes distinct queries in parallel (eliminating sequential waterfall latency).
 */
export async function enrichMapFeaturesWithGeocode(
  features: MapFeature[],
  signal?: AbortSignal,
): Promise<MapFeature[]> {
  const pending = features.filter(
    (f): f is MapPlace => f.kind === 'place' && placeNeedsGeocode(f) && !!geocodeTextForPlace(f),
  );
  if (pending.length === 0) return features;

  const uniqueQueries = new Map<string, string>();
  for (const place of pending) {
    const query = geocodeTextForPlace(place);
    if (!query) continue;
    const key = cacheKey(query);
    if (!uniqueQueries.has(key)) uniqueQueries.set(key, query);
  }

  const resolvedByQueryKey = new Map<string, LatLng>();
  await Promise.all(
    Array.from(uniqueQueries.entries()).map(async ([key, query]) => {
      const coords = await geocodeQuery(query, signal);
      if (coords) resolvedByQueryKey.set(key, coords);
    }),
  );

  if (resolvedByQueryKey.size === 0) return features;

  return features.map((f) => {
    if (f.kind !== 'place' || !placeNeedsGeocode(f)) return f;
    const query = geocodeTextForPlace(f);
    if (!query) return f;
    const coords = resolvedByQueryKey.get(cacheKey(query));
    if (!coords) return f;
    return {
      ...f,
      lat: coords.lat,
      lng: coords.lng,
      previewUrl: f.previewUrl || staticMapPreviewUrl(coords.lat, coords.lng),
    };
  });
}

/** Test helper — clear geocode cache between cases. */
export function clearGeocodeCache(): void {
  cache.clear();
  inFlight.clear();
}
