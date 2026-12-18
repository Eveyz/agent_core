export type MapProvider = 'google' | 'amap' | 'unknown';

export type MapPlace = {
  kind: 'place';
  id: string;
  name: string;
  address?: string;
  lat?: number;
  lng?: number;
  /** Google Place ID without the `places/` prefix. */
  placeId?: string;
  /** Deep link opened when the card is clicked. */
  mapUrl: string;
  /** Optional static preview (no product API key). */
  previewUrl?: string;
  provider: MapProvider;
  toolName: string;
  callId: string;
};

export type MapRoute = {
  kind: 'route';
  id: string;
  title: string;
  summary?: string;
  distanceText?: string;
  durationText?: string;
  originLat?: number;
  originLng?: number;
  destLat?: number;
  destLng?: number;
  /** Optional path as [lat, lng] pairs for interactive map drawing. */
  polyline?: Array<[number, number]>;
  mapUrl: string;
  previewUrl?: string;
  provider: MapProvider;
  toolName: string;
  callId: string;
};

export type MapFeature = MapPlace | MapRoute;

export const FEATURED_MAP_LIMIT = 3;

const MAP_TOOL_RE =
  /(search_places|compute_routes|maps_(?:text_search|around_search|search_detail|geo|regeocode|direction_|bicycling|distance)|lookup_weather|resolve_names|resolve_maps_urls)/i;

export function isMapToolName(name: string): boolean {
  if (!name) return false;
  if (MAP_TOOL_RE.test(name)) return true;
  const lower = name.toLowerCase();
  return (
    lower.includes('amap') ||
    lower.includes('gaode') ||
    lower.includes('maps-grounding') ||
    lower.includes('mapstools') ||
    /__maps_/.test(lower)
  );
}

export function inferMapProvider(toolName: string): MapProvider {
  const lower = toolName.toLowerCase();
  if (lower.includes('amap') || lower.includes('gaode')) {
    return 'amap';
  }
  // Official Amap MCP tool names: maps_text_search, maps_direction_driving, …
  if (
    /(?:^|__)maps_(?:text_search|around_search|search_detail|geo|regeocode|direction_|bicycling|distance|weather|ip_location)/.test(
      lower,
    )
  ) {
    return 'amap';
  }
  if (
    lower.includes('search_places') ||
    lower.includes('compute_routes') ||
    lower.includes('lookup_weather') ||
    lower.includes('mapstools') ||
    lower.includes('grounding') ||
    lower.includes('google')
  ) {
    return 'google';
  }
  return 'unknown';
}

export function isFiniteCoord(n: unknown): n is number {
  return typeof n === 'number' && Number.isFinite(n);
}

export function asNumber(v: unknown): number | undefined {
  if (isFiniteCoord(v)) return v;
  if (typeof v === 'string' && v.trim()) {
    const n = Number(v);
    if (Number.isFinite(n)) return n;
  }
  return undefined;
}

/** Parse Amap `"lng,lat"` or Google-style objects. */
export function parseLatLng(value: unknown): { lat: number; lng: number } | null {
  if (!value) return null;

  if (typeof value === 'string') {
    const parts = value.split(',').map((p) => p.trim());
    if (parts.length >= 2) {
      const a = Number(parts[0]);
      const b = Number(parts[1]);
      if (!Number.isFinite(a) || !Number.isFinite(b)) return null;
      // Amap Web is lng,lat; Google strings are rarely used this way.
      // Heuristic: China lng is ~73–135, lat ~18–54 → if |a|>|b| and a in lng range, treat as lng,lat.
      if (Math.abs(a) > 90 || (Math.abs(a) > Math.abs(b) && Math.abs(a) <= 180)) {
        return { lng: a, lat: b };
      }
      return { lat: a, lng: b };
    }
    return null;
  }

  if (typeof value === 'object') {
    const row = value as Record<string, unknown>;
    const nested =
      (row.lat_lng && typeof row.lat_lng === 'object'
        ? (row.lat_lng as Record<string, unknown>)
        : null) ||
      (row.latLng && typeof row.latLng === 'object'
        ? (row.latLng as Record<string, unknown>)
        : null) ||
      (row.location && typeof row.location === 'object'
        ? (row.location as Record<string, unknown>)
        : null);
    const lat =
      asNumber(row.latitude) ??
      asNumber(row.lat) ??
      (nested
        ? (asNumber(nested.latitude) ?? asNumber(nested.lat))
        : undefined);
    const lng =
      asNumber(row.longitude) ??
      asNumber(row.lng) ??
      asNumber(row.lon) ??
      (nested
        ? (asNumber(nested.longitude) ?? asNumber(nested.lng) ?? asNumber(nested.lon))
        : undefined);
    if (lat !== undefined && lng !== undefined) return { lat, lng };
  }

  return null;
}

export function staticMapPreviewUrl(lat: number, lng: number): string {
  // Key-free OSM static preview. GCJ-02 (Amap) will be slightly offset on OSM — acceptable for MVP.
  const center = `${lat.toFixed(6)},${lng.toFixed(6)}`;
  return `https://staticmap.openstreetmap.de/staticmap.php?center=${center}&zoom=15&size=400x220&maptype=mapnik&markers=${center},red-pushpin`;
}

export function googlePlaceMapUrl(opts: {
  lat?: number;
  lng?: number;
  name?: string;
  placeUrl?: string;
  placeId?: string;
}): string {
  if (opts.placeUrl && /^https?:\/\//i.test(opts.placeUrl)) return opts.placeUrl;
  if (opts.placeId) {
    const id = encodeURIComponent(opts.placeId);
    if (opts.name?.trim()) {
      return `https://www.google.com/maps/search/?api=1&query=${encodeURIComponent(opts.name.trim())}&query_place_id=${id}`;
    }
    return `https://www.google.com/maps/search/?api=1&query_place_id=${id}`;
  }
  if (opts.name?.trim()) {
    return `https://www.google.com/maps/search/?api=1&query=${encodeURIComponent(opts.name.trim())}`;
  }
  if (opts.lat !== undefined && opts.lng !== undefined) {
    return `https://www.google.com/maps/search/?api=1&query=${opts.lat},${opts.lng}`;
  }
  return 'https://www.google.com/maps';
}

export function amapPlaceMapUrl(opts: {
  lat?: number;
  lng?: number;
  name?: string;
}): string {
  if (opts.lat !== undefined && opts.lng !== undefined) {
    const name = encodeURIComponent(opts.name?.trim() || 'Place');
    return `https://uri.amap.com/marker?position=${opts.lng},${opts.lat}&name=${name}`;
  }
  if (opts.name?.trim()) {
    return `https://uri.amap.com/search?keyword=${encodeURIComponent(opts.name.trim())}`;
  }
  return 'https://www.amap.com';
}

export function googleDirectionsUrl(opts: {
  originLat?: number;
  originLng?: number;
  destLat?: number;
  destLng?: number;
  originName?: string;
  destName?: string;
}): string {
  const origin =
    opts.originLat !== undefined && opts.originLng !== undefined
      ? `${opts.originLat},${opts.originLng}`
      : opts.originName?.trim() || '';
  const destination =
    opts.destLat !== undefined && opts.destLng !== undefined
      ? `${opts.destLat},${opts.destLng}`
      : opts.destName?.trim() || '';
  if (!origin || !destination) return 'https://www.google.com/maps/dir/';
  return `https://www.google.com/maps/dir/?api=1&origin=${encodeURIComponent(origin)}&destination=${encodeURIComponent(destination)}`;
}

export function amapDirectionsUrl(opts: {
  originLat?: number;
  originLng?: number;
  destLat?: number;
  destLng?: number;
  originName?: string;
  destName?: string;
}): string {
  if (
    opts.originLat !== undefined &&
    opts.originLng !== undefined &&
    opts.destLat !== undefined &&
    opts.destLng !== undefined
  ) {
    const fromName = encodeURIComponent(opts.originName || 'Start');
    const toName = encodeURIComponent(opts.destName || 'End');
    return `https://uri.amap.com/navigation?from=${opts.originLng},${opts.originLat},${fromName}&to=${opts.destLng},${opts.destLat},${toName}&mode=car`;
  }
  return 'https://www.amap.com';
}

export function placeMapUrl(
  provider: MapProvider,
  opts: { lat?: number; lng?: number; name?: string; placeUrl?: string; placeId?: string },
): string {
  if (provider === 'amap') return amapPlaceMapUrl(opts);
  return googlePlaceMapUrl(opts);
}

export function routeMapUrl(
  provider: MapProvider,
  opts: {
    originLat?: number;
    originLng?: number;
    destLat?: number;
    destLng?: number;
    originName?: string;
    destName?: string;
  },
): string {
  if (provider === 'amap') return amapDirectionsUrl(opts);
  return googleDirectionsUrl(opts);
}

/** Key-free Google Maps iframe URL. Leaflet is only used when this cannot be built. */
export function googleMapsEmbedUrl(feature: MapFeature): string | undefined {
  if (feature.kind === 'place') {
    if (feature.lat !== undefined && feature.lng !== undefined) {
      return googleEmbedAt(feature.lat, feature.lng, 17, feature.name);
    }
    if (feature.name.trim()) {
      return `https://www.google.com/maps?q=${encodeURIComponent(feature.name.trim())}&z=16&output=embed`;
    }
    return undefined;
  }

  const origin =
    feature.originLat !== undefined && feature.originLng !== undefined
      ? `${feature.originLat},${feature.originLng}`
      : feature.title.split('→')[0]?.trim() || '';
  const dest =
    feature.destLat !== undefined && feature.destLng !== undefined
      ? `${feature.destLat},${feature.destLng}`
      : feature.title.split('→')[1]?.trim() || '';
  if (!origin || !dest) return undefined;
  return `https://www.google.com/maps?saddr=${encodeURIComponent(origin)}&daddr=${encodeURIComponent(dest)}&output=embed`;
}

/** Coordinate embed. `q=place_id:` is ignored by this endpoint and shows the world. */
function googleEmbedAt(lat: number, lng: number, zoom: number, name?: string): string {
  const label = name?.trim() && !/^Place\s/i.test(name) ? name.trim() : '';
  const q = label ? `${lat},${lng}(${label})` : `${lat},${lng}`;
  return `https://www.google.com/maps?q=${encodeURIComponent(q)}&ll=${lat},${lng}&z=${zoom}&output=embed`;
}

export function prefersGoogleEmbed(features: MapFeature[]): boolean {
  return features.some((f) => f.provider === 'google' && !!googleMapsEmbedUrl(f));
}

/** True when Leaflet can draw markers/polylines (needs lat/lng). Place-ID-only cards are false. */
export function hasMapGeometry(features: MapFeature[]): boolean {
  for (const f of features) {
    if (f.kind === 'place' && f.lat !== undefined && f.lng !== undefined) return true;
    if (f.kind === 'route') {
      if (f.polyline && f.polyline.length >= 2) return true;
      if (
        f.originLat !== undefined &&
        f.originLng !== undefined &&
        f.destLat !== undefined &&
        f.destLng !== undefined
      ) {
        return true;
      }
    }
  }
  return false;
}

export function providerLabel(provider: MapProvider): string {
  if (provider === 'amap') return 'Amap';
  if (provider === 'google') return 'Google Maps';
  return 'Maps';
}
