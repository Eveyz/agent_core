import {
  asNumber,
  inferMapProvider,
  isMapToolName,
  parseLatLng,
  placeMapUrl,
  routeMapUrl,
  staticMapPreviewUrl,
  type MapFeature,
  type MapPlace,
  type MapProvider,
  type MapRoute,
} from './mapProviders';

function isUsefulPlaceName(name: string): boolean {
  const trimmed = cleanPlaceName(name);
  if (!trimmed) return false;
  if (/^-?\s*google\s*maps\s*$/i.test(trimmed)) return false;
  if (/^maps?$/i.test(trimmed)) return false;
  return true;
}

/** Drop Grounding Lite branding suffixes like "Admiralty Station - Google Maps". */
export function cleanPlaceName(name: string): string {
  return name
    .replace(/\s*[-–—]\s*Google Maps\s*$/i, '')
    .replace(/\s*\(\s*Google Maps\s*\)\s*$/i, '')
    .trim();
}

/** Pull bolded place labels from a Grounding Lite summary, in citation order. */
export function placeNamesFromSummary(summary: string | undefined): string[] {
  if (!summary) return [];
  const bold = [...summary.matchAll(/\*\*([^*]+)\*\*/g)].map((m) => m[1].trim());
  return bold.filter(isUsefulPlaceName);
}

function displayNameFromRow(row: Record<string, unknown>): string {
  const displayName = row.displayName;
  if (typeof displayName === 'string' && isUsefulPlaceName(displayName)) {
    return cleanPlaceName(displayName);
  }
  if (displayName && typeof displayName === 'object') {
    const text = (displayName as { text?: unknown }).text;
    if (typeof text === 'string' && isUsefulPlaceName(text)) return cleanPlaceName(text);
  }
  for (const key of ['name', 'title', 'place_name', 'poi_name'] as const) {
    const v = row[key];
    if (typeof v === 'string' && isUsefulPlaceName(v)) return cleanPlaceName(v);
  }
  // Google Maps Grounding Lite PlaceView uses attribution.title — but often
  // just " - Google Maps", which is branding, not a place name.
  const attribution = row.attribution;
  if (attribution && typeof attribution === 'object') {
    const title = (attribution as { title?: unknown }).title;
    if (typeof title === 'string' && isUsefulPlaceName(title)) return cleanPlaceName(title);
  }
  return '';
}

function addressFromRow(row: Record<string, unknown>): string | undefined {
  for (const key of [
    'formattedAddress',
    'formatted_address',
    'address',
    'vicinity',
    'shortAddress',
  ] as const) {
    const v = row[key];
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return undefined;
}

function googleMapsPlaceUrlFromRow(row: Record<string, unknown>): string | undefined {
  const links = row.googleMapsLinks;
  if (links && typeof links === 'object') {
    const placeUrl = (links as { placeUrl?: unknown }).placeUrl;
    if (typeof placeUrl === 'string' && /^https?:\/\//i.test(placeUrl)) return placeUrl;
  }
  for (const key of ['placeUrl', 'googleMapsUri', 'maps_url', 'url'] as const) {
    const v = row[key];
    if (typeof v === 'string' && /google\.[^/]+\/maps|maps\.app\.goo\.gl/i.test(v)) return v;
  }
  return undefined;
}

function normalizePlaceId(raw: string): string {
  return raw.trim().replace(/^places\//, '');
}

/** Extract Google Place ID from PlaceView / resolve_names Entity shapes. */
export function placeIdFromRow(row: Record<string, unknown>): string | undefined {
  const fromEntity = (entity: unknown): string | undefined => {
    if (!entity || typeof entity !== 'object') return undefined;
    const place = (entity as { place?: unknown }).place;
    if (typeof place === 'string' && place.trim()) return normalizePlaceId(place);
    return undefined;
  };

  const nested =
    fromEntity(row.entity) ||
    fromEntity(row.result) ||
    (typeof row.place === 'string' ? normalizePlaceId(row.place) : undefined);
  if (nested) return nested;

  if (typeof row.id === 'string' && row.id.trim()) {
    const id = row.id.trim();
    if (id.startsWith('places/') || id.startsWith('ChIJ') || id.startsWith('ChI')) {
      return normalizePlaceId(id);
    }
  }
  return undefined;
}

function confidenceLabel(value: unknown): string | undefined {
  if (typeof value !== 'string' || !value.trim()) return undefined;
  const upper = value.trim().toUpperCase();
  if (upper === 'HIGH') return 'High confidence';
  if (upper === 'MEDIUM') return 'Medium confidence';
  if (upper === 'LOW') return 'Low confidence';
  if (upper === 'CONFIDENCE_UNSPECIFIED') return undefined;
  return value.trim();
}

function coordsFromRow(row: Record<string, unknown>): { lat: number; lng: number } | null {
  return (
    parseLatLng(row.location) ||
    parseLatLng(row.latLng) ||
    parseLatLng(row.lat_lng) ||
    parseLatLng({
      latitude: row.latitude ?? row.lat,
      longitude: row.longitude ?? row.lng ?? row.lon,
    })
  );
}

function makePlace(
  row: Record<string, unknown>,
  toolName: string,
  callId: string,
  index: number,
  provider: MapProvider,
  fallbackName?: string,
): MapPlace | null {
  const name =
    displayNameFromRow(row) ||
    (fallbackName && isUsefulPlaceName(fallbackName) ? fallbackName.trim() : '') ||
    addressFromRow(row) ||
    '';
  const coords = coordsFromRow(row);
  const placeUrl = googleMapsPlaceUrlFromRow(row);
  const placeId = placeIdFromRow(row);
  if (!name && !coords && !placeUrl && !placeId) return null;

  const label =
    name ||
    (coords ? `${coords.lat.toFixed(4)}, ${coords.lng.toFixed(4)}` : '') ||
    (placeId ? `Place ${placeId.slice(0, 8)}` : 'Place');
  const mapUrl = placeMapUrl(provider, {
    lat: coords?.lat,
    lng: coords?.lng,
    name: isUsefulPlaceName(label) ? label : undefined,
    placeUrl,
    placeId,
  });
  const confidence = confidenceLabel(row.confidence);

  return {
    kind: 'place',
    id: `${callId}:place:${placeId || (typeof row.id === 'string' ? row.id : index)}`,
    name: label,
    address: addressFromRow(row) || confidence,
    lat: coords?.lat,
    lng: coords?.lng,
    placeId,
    mapUrl,
    previewUrl:
      provider === 'google' || !coords
        ? undefined
        : staticMapPreviewUrl(coords.lat, coords.lng),
    provider,
    toolName,
    callId,
  };
}

function formatMeters(m: number): string {
  if (m >= 1000) return `${(m / 1000).toFixed(m >= 10000 ? 0 : 1)} km`;
  return `${Math.round(m)} m`;
}

function formatDurationSeconds(sec: number): string {
  if (sec < 60) return `${Math.round(sec)}s`;
  const mins = Math.round(sec / 60);
  if (mins < 60) return `${mins} min`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return m ? `${h} h ${m} min` : `${h} h`;
}

function distanceTextFromRow(row: Record<string, unknown>): string | undefined {
  const meters = asNumber(row.distanceMeters) ?? asNumber(row.distance);
  if (meters !== undefined) {
    if (typeof row.distance === 'string' && /km|米|m/i.test(row.distance)) return row.distance;
    return formatMeters(meters);
  }
  if (typeof row.distance === 'string' && row.distance.trim()) return row.distance.trim();
  return undefined;
}

function durationTextFromRow(row: Record<string, unknown>): string | undefined {
  const duration = row.duration;
  if (typeof duration === 'string' && duration.trim()) {
    const secMatch = duration.trim().match(/^(\d+(?:\.\d+)?)s$/i);
    if (secMatch) return formatDurationSeconds(Number(secMatch[1]));
    return duration.trim();
  }
  const sec =
    asNumber(row.duration_seconds) ??
    asNumber(row.durationSeconds) ??
    asNumber(row.duration);
  if (sec !== undefined) return formatDurationSeconds(sec);
  return undefined;
}

function simplifyPolyline(
  pts: Array<[number, number]>,
  maxPoints: number,
): Array<[number, number]> {
  if (pts.length <= maxPoints) return pts;
  const out: Array<[number, number]> = [];
  const step = (pts.length - 1) / (maxPoints - 1);
  for (let i = 0; i < maxPoints; i++) {
    out.push(pts[Math.round(i * step)]);
  }
  return out;
}

function parsePolyline(value: unknown): Array<[number, number]> | undefined {
  if (!value) return undefined;

  if (Array.isArray(value)) {
    const pts: Array<[number, number]> = [];
    for (const item of value) {
      const c = parseLatLng(item);
      if (c) pts.push([c.lat, c.lng]);
    }
    return pts.length >= 2 ? simplifyPolyline(pts, 80) : undefined;
  }

  if (typeof value === 'string' && value.includes(';')) {
    const pts: Array<[number, number]> = [];
    for (const part of value.split(';')) {
      const c = parseLatLng(part.trim());
      if (c) pts.push([c.lat, c.lng]);
    }
    return pts.length >= 2 ? simplifyPolyline(pts, 80) : undefined;
  }

  if (typeof value === 'object') {
    const row = value as Record<string, unknown>;
    return (
      parsePolyline(row.points) ||
      parsePolyline(row.coordinates) ||
      parsePolyline(row.encodedPolyline) ||
      parsePolyline(row.polyline)
    );
  }

  return undefined;
}

function makeRoute(
  row: Record<string, unknown>,
  toolName: string,
  callId: string,
  index: number,
  provider: MapProvider,
  fallbackOrigin?: { lat: number; lng: number; name?: string },
  fallbackDest?: { lat: number; lng: number; name?: string },
): MapRoute | null {
  const origin =
    parseLatLng(row.origin) ||
    parseLatLng(row.start) ||
    parseLatLng(row.start_location) ||
    fallbackOrigin ||
    null;
  const dest =
    parseLatLng(row.destination) ||
    parseLatLng(row.end) ||
    parseLatLng(row.end_location) ||
    fallbackDest ||
    null;

  const originName =
    (typeof row.origin_name === 'string' && row.origin_name) ||
    (typeof row.originName === 'string' && row.originName) ||
    (typeof row.origin === 'object' &&
      row.origin &&
      typeof (row.origin as { address?: unknown }).address === 'string' &&
      (row.origin as { address: string }).address) ||
    fallbackOrigin?.name;
  const destName =
    (typeof row.destination_name === 'string' && row.destination_name) ||
    (typeof row.destinationName === 'string' && row.destinationName) ||
    (typeof row.destination === 'object' &&
      row.destination &&
      typeof (row.destination as { address?: unknown }).address === 'string' &&
      (row.destination as { address: string }).address) ||
    fallbackDest?.name;

  const distanceText = distanceTextFromRow(row);
  const durationText = durationTextFromRow(row);
  const polyline =
    parsePolyline(row.polyline) ||
    parsePolyline(row.steps) ||
    (origin && dest
      ? ([[origin.lat, origin.lng], [dest.lat, dest.lng]] as Array<[number, number]>)
      : undefined);

  if (!origin && !dest && !distanceText && !durationText) return null;

  const titleParts = [originName || 'Start', destName || 'End'];
  const title = `${titleParts[0]} → ${titleParts[1]}`;
  const summaryParts = [distanceText, durationText].filter(Boolean);
  const midLat =
    origin && dest ? (origin.lat + dest.lat) / 2 : origin?.lat ?? dest?.lat;
  const midLng =
    origin && dest ? (origin.lng + dest.lng) / 2 : origin?.lng ?? dest?.lng;

  return {
    kind: 'route',
    id: `${callId}:route:${index}`,
    title,
    summary: summaryParts.length ? summaryParts.join(' · ') : undefined,
    distanceText,
    durationText,
    originLat: origin?.lat,
    originLng: origin?.lng,
    destLat: dest?.lat,
    destLng: dest?.lng,
    polyline,
    mapUrl: routeMapUrl(provider, {
      originLat: origin?.lat,
      originLng: origin?.lng,
      destLat: dest?.lat,
      destLng: dest?.lng,
      originName: typeof originName === 'string' ? originName : undefined,
      destName: typeof destName === 'string' ? destName : undefined,
    }),
    previewUrl:
      provider !== 'google' && midLat !== undefined && midLng !== undefined
        ? staticMapPreviewUrl(midLat, midLng)
        : undefined,
    provider,
    toolName,
    callId,
  };
}

/** Pull the first JSON value from MCP text (may be wrapped in prose). */
export function extractJsonValue(result: string): unknown | null {
  const trimmed = result.trim();
  if (!trimmed) return null;

  const tryParse = (s: string): unknown | null => {
    try {
      return JSON.parse(s);
    } catch {
      return null;
    }
  };

  const direct = tryParse(trimmed);
  if (direct !== null) return direct;

  const fence = trimmed.match(/```(?:json)?\s*([\s\S]*?)```/i);
  if (fence) {
    const fromFence = tryParse(fence[1].trim());
    if (fromFence !== null) return fromFence;
  }

  const startObj = trimmed.indexOf('{');
  const startArr = trimmed.indexOf('[');
  let start = -1;
  if (startObj >= 0 && startArr >= 0) start = Math.min(startObj, startArr);
  else start = Math.max(startObj, startArr);
  if (start < 0) return null;

  const open = trimmed[start];
  const close = open === '{' ? '}' : ']';
  let depth = 0;
  let inString = false;
  let escape = false;
  for (let i = start; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (inString) {
      if (escape) escape = false;
      else if (ch === '\\') escape = true;
      else if (ch === '"') inString = false;
      continue;
    }
    if (ch === '"') {
      inString = true;
      continue;
    }
    if (ch === open) depth++;
    else if (ch === close) {
      depth--;
      if (depth === 0) {
        return tryParse(trimmed.slice(start, i + 1));
      }
    }
  }
  return null;
}

function collectPlaceArrays(root: unknown): unknown[] {
  if (!root || typeof root !== 'object') return [];
  if (Array.isArray(root)) return root;

  const obj = root as Record<string, unknown>;
  const keys = [
    'places',
    'pois',
    'results',
    'entities',
    'candidates',
    'geocodes',
  ] as const;
  for (const key of keys) {
    if (Array.isArray(obj[key])) return obj[key] as unknown[];
  }

  for (const v of Object.values(obj)) {
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      const nested = collectPlaceArrays(v);
      if (nested.length) return nested;
    }
  }
  return [];
}

function collectRouteArrays(root: unknown): unknown[] {
  if (!root || typeof root !== 'object') return [];
  if (Array.isArray(root)) return root;

  const obj = root as Record<string, unknown>;
  for (const key of ['routes', 'paths', 'route'] as const) {
    const v = obj[key];
    if (Array.isArray(v)) return v;
    if (v && typeof v === 'object') return [v];
  }
  for (const v of Object.values(obj)) {
    if (v && typeof v === 'object' && !Array.isArray(v)) {
      const nested = collectRouteArrays(v);
      if (nested.length) return nested;
    }
  }
  return [];
}

function endpointFromRoot(
  root: Record<string, unknown>,
  which: 'origin' | 'destination',
): { lat: number; lng: number; name?: string } | undefined {
  const raw = root[which] ?? root[which === 'origin' ? 'start' : 'end'];
  const coords = parseLatLng(raw);
  let name: string | undefined;
  if (raw && typeof raw === 'object') {
    const row = raw as Record<string, unknown>;
    const n = displayNameFromRow(row);
    if (n) name = n;
    else if (typeof row.address === 'string') name = row.address;
  } else if (typeof raw === 'string' && raw.trim()) {
    name = raw.trim();
  }
  if (!coords) {
    return name ? { lat: NaN, lng: NaN, name } : undefined;
  }
  return { ...coords, name };
}

function cleanEndpoint(
  ep?: { lat: number; lng: number; name?: string },
): { lat: number; lng: number; name?: string } | undefined {
  if (!ep) return undefined;
  if (!Number.isFinite(ep.lat) || !Number.isFinite(ep.lng)) {
    return ep.name ? { lat: NaN, lng: NaN, name: ep.name } : undefined;
  }
  return ep;
}

export function parseMapFeaturesFromJson(
  result: string,
  toolName: string,
  callId: string,
  toolArgs?: unknown,
): MapFeature[] {
  const parsed = extractJsonValue(result);
  if (parsed === null && !toolArgs) return [];

  const provider = inferMapProvider(toolName);
  const out: MapFeature[] = [];
  const lower = toolName.toLowerCase();
  const preferRoutes =
    lower.includes('compute_routes') ||
    lower.includes('direction') ||
    lower.includes('bicycling') ||
    lower.includes('distance');

  const rootObj =
    parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : null;
  const argsObj =
    toolArgs && typeof toolArgs === 'object' && !Array.isArray(toolArgs)
      ? (toolArgs as Record<string, unknown>)
      : typeof toolArgs === 'string'
        ? (() => {
            try {
              const v = JSON.parse(toolArgs);
              return v && typeof v === 'object' && !Array.isArray(v)
                ? (v as Record<string, unknown>)
                : null;
            } catch {
              return null;
            }
          })()
        : null;

  if (
    preferRoutes ||
    (rootObj && (rootObj.routes || rootObj.paths)) ||
    (parsed === null && argsObj)
  ) {
    const routes = parsed !== null ? collectRouteArrays(parsed) : [];
    const origin =
      cleanEndpoint(rootObj ? endpointFromRoot(rootObj, 'origin') : undefined) ||
      cleanEndpoint(argsObj ? endpointFromRoot(argsObj, 'origin') : undefined);
    const dest =
      cleanEndpoint(rootObj ? endpointFromRoot(rootObj, 'destination') : undefined) ||
      cleanEndpoint(argsObj ? endpointFromRoot(argsObj, 'destination') : undefined);

    const originFb = origin && Number.isFinite(origin.lat) ? origin : undefined;
    const destFb = dest && Number.isFinite(dest.lat) ? dest : undefined;
    const originNameOnly = origin && !Number.isFinite(origin.lat) ? origin.name : undefined;
    const destNameOnly = dest && !Number.isFinite(dest.lat) ? dest.name : undefined;

    routes.forEach((item, i) => {
      if (!item || typeof item !== 'object') return;
      const row = { ...(item as Record<string, unknown>) };
      if (originNameOnly && !row.origin_name) row.origin_name = originNameOnly;
      if (destNameOnly && !row.destination_name) row.destination_name = destNameOnly;
      const route = makeRoute(row, toolName, callId, i, provider, originFb, destFb);
      if (route) out.push(route);
    });
    if (out.length === 0 && (rootObj || argsObj)) {
      const row = { ...(rootObj || {}) };
      if (originNameOnly) row.origin_name = originNameOnly;
      if (destNameOnly) row.destination_name = destNameOnly;
      if (argsObj?.travelMode && !row.travelMode) row.travelMode = argsObj.travelMode;
      const route = makeRoute(row, toolName, callId, 0, provider, originFb, destFb);
      if (route) out.push(route);
    }
  }

  if (parsed !== null) {
    const places = collectPlaceArrays(parsed);
    const summaryNames = placeNamesFromSummary(
      typeof rootObj?.summary === 'string' ? rootObj.summary : undefined,
    );
    const queryFallback =
      (typeof argsObj?.textQuery === 'string' && argsObj.textQuery) ||
      (typeof argsObj?.text_query === 'string' && argsObj.text_query) ||
      undefined;
    const resolveQueryNames: string[] = Array.isArray(argsObj?.queries)
      ? (argsObj.queries as unknown[])
          .map((q) => {
            if (typeof q === 'string') return q;
            if (q && typeof q === 'object' && typeof (q as { text?: unknown }).text === 'string') {
              return (q as { text: string }).text;
            }
            return '';
          })
          .filter(Boolean)
      : [];

    places.forEach((item, i) => {
      if (!item || typeof item !== 'object') return;
      const row = item as Record<string, unknown>;
      if (
        row.entity === undefined &&
        row.place === undefined &&
        !coordsFromRow(row) &&
        !googleMapsPlaceUrlFromRow(row) &&
        !displayNameFromRow(row) &&
        !placeIdFromRow(row)
      ) {
        return;
      }
      const place = makePlace(
        row,
        toolName,
        callId,
        i,
        provider,
        summaryNames[i] ||
          resolveQueryNames[i] ||
          (places.length === 1 ? queryFallback : undefined),
      );
      if (place) out.push(place);
    });

    if (
      out.length === 0 &&
      rootObj &&
      (rootObj.location ||
        rootObj.latitude ||
        rootObj.name ||
        rootObj.attribution ||
        rootObj.googleMapsLinks ||
        rootObj.entity)
    ) {
      const place = makePlace(
        rootObj,
        toolName,
        callId,
        0,
        provider,
        summaryNames[0] || resolveQueryNames[0] || queryFallback,
      );
      if (place) out.push(place);
    }
  }

  return out;
}

/** Compact map MCP JSON so the 5000-char UI truncate keeps places/routes parseable. */
export function compactMapToolResult(toolName: string, result: string): string {
  if (!isMapToolName(toolName) || !result) return result;
  const parsed = extractJsonValue(result);
  if (parsed === null || typeof parsed !== 'object') return result;

  const root = parsed as Record<string, unknown>;
  const summaryNames = placeNamesFromSummary(
    typeof root.summary === 'string' ? root.summary : undefined,
  );

  const compactPlace = (item: unknown, index: number): Record<string, unknown> | null => {
    if (!item || typeof item !== 'object') return null;
    const row = item as Record<string, unknown>;
    const coords = coordsFromRow(row);
    const name = displayNameFromRow(row) || summaryNames[index] || '';
    const address = addressFromRow(row);
    const placeUrl = googleMapsPlaceUrlFromRow(row);
    const placeId = placeIdFromRow(row);
    const out: Record<string, unknown> = {};
    if (placeId) {
      out.id = placeId;
      out.entity = { place: `places/${placeId}` };
    } else if (typeof row.id === 'string') {
      out.id = row.id;
    }
    if (name && isUsefulPlaceName(name)) out.name = name;
    if (address) out.address = address;
    if (typeof row.confidence === 'string') out.confidence = row.confidence;
    if (coords) out.location = { latitude: coords.lat, longitude: coords.lng };
    if (placeUrl) out.googleMapsLinks = { placeUrl };
    if (row.attribution && typeof row.attribution === 'object') {
      const title = (row.attribution as { title?: unknown }).title;
      if (typeof title === 'string' && isUsefulPlaceName(title)) {
        out.attribution = { title: title.trim() };
      }
    }
    return Object.keys(out).length ? out : null;
  };

  const compactRoute = (item: unknown): Record<string, unknown> | null => {
    if (!item || typeof item !== 'object') return null;
    const row = item as Record<string, unknown>;
    const out: Record<string, unknown> = {};
    if (row.distanceMeters !== undefined) out.distanceMeters = row.distanceMeters;
    else if (row.distance !== undefined) out.distance = row.distance;
    if (row.duration !== undefined) out.duration = row.duration;
    const origin = parseLatLng(row.origin) || parseLatLng(row.start);
    const dest = parseLatLng(row.destination) || parseLatLng(row.end);
    if (origin) out.origin = { latitude: origin.lat, longitude: origin.lng };
    if (dest) out.destination = { latitude: dest.lat, longitude: dest.lng };
    const poly = parsePolyline(row.polyline) || parsePolyline(row.steps);
    if (poly) {
      out.polyline = poly.map(([lat, lng]) => `${lng},${lat}`).join(';');
    }
    return Object.keys(out).length ? out : null;
  };

  const compacted: Record<string, unknown> = {};

  if (typeof root.summary === 'string') {
    compacted.summary = root.summary.slice(0, 400);
  }

  const places = collectPlaceArrays(parsed)
    .map(compactPlace)
    .filter((p): p is Record<string, unknown> => !!p)
    .slice(0, 12);
  if (places.length) {
    if (Array.isArray(root.pois)) compacted.pois = places;
    else compacted.places = places;
  }

  const routes = collectRouteArrays(parsed)
    .map(compactRoute)
    .filter((r): r is Record<string, unknown> => !!r)
    .slice(0, 3);
  if (routes.length) compacted.routes = routes;

  for (const key of ['origin', 'destination'] as const) {
    const c = parseLatLng(root[key]);
    if (c) compacted[key] = { latitude: c.lat, longitude: c.lng };
    else if (root[key] && typeof root[key] === 'object') {
      const addr = (root[key] as { address?: unknown }).address;
      if (typeof addr === 'string') compacted[key] = { address: addr };
    }
  }

  if (Object.keys(compacted).length === 0) return result;

  try {
    return JSON.stringify(compacted);
  } catch {
    return result;
  }
}
