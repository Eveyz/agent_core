import type { TurnBlock } from '../../features/chat/types';
import {
  FEATURED_MAP_LIMIT,
  isMapToolName,
  type MapFeature,
} from './mapProviders';
import { extractJsonValue, parseMapFeaturesFromJson } from './mapParsers';

export * from './mapProviders';
export * from './mapParsers';

export function dedupeMapFeatures(features: MapFeature[]): MapFeature[] {
  const seen = new Set<string>();
  const out: MapFeature[] = [];
  for (const f of features) {
    const key =
      f.kind === 'place'
        ? `p:${(f.lat ?? '').toString()},${(f.lng ?? '').toString()}:${f.name.toLowerCase()}:${f.mapUrl}`
        : `r:${f.title.toLowerCase()}:${f.summary || ''}:${f.mapUrl}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(f);
  }
  return out;
}

const MAP_HINT_KEYS_RE = /"(?:places|pois|routes|paths|geocodes)"/;
const mapFeaturesBlockCache = new WeakMap<TurnBlock, MapFeature[]>();
const EMPTY_MAP_FEATURES: MapFeature[] = [];

export function extractMapFeaturesFromBlocks(blocks: TurnBlock[]): MapFeature[] {
  const collected: MapFeature[] = [];
  for (const block of blocks) {
    if (block.type !== 'tool' || block.is_error || !block.result) continue;
    const cached = mapFeaturesBlockCache.get(block);
    if (cached !== undefined) {
      if (cached.length > 0) collected.push(...cached);
      continue;
    }

    let extracted: MapFeature[] = EMPTY_MAP_FEATURES;
    if (!isMapToolName(block.name)) {
      // Cheap pre-filter: avoid full brace-scanning + double JSON.parse on ordinary tool output.
      if (MAP_HINT_KEYS_RE.test(block.result)) {
        const parsed = extractJsonValue(block.result);
        if (
          parsed &&
          typeof parsed === 'object' &&
          !Array.isArray(parsed) &&
          (
            'places' in parsed ||
            'pois' in parsed ||
            'routes' in parsed ||
            'paths' in parsed ||
            'geocodes' in parsed
          )
        ) {
          const maybe = parseMapFeaturesFromJson(
            block.result,
            block.name,
            block.call_id,
            block.args,
          );
          const hasCoords = maybe.some(
            (f) =>
              (f.kind === 'place' && f.lat !== undefined && f.lng !== undefined) ||
              (f.kind === 'route' &&
                ((f.originLat !== undefined && f.originLng !== undefined) ||
                  (f.destLat !== undefined && f.destLng !== undefined) ||
                  !!f.summary)),
          );
          if (hasCoords || maybe.some((f) => f.kind === 'route')) {
            extracted = maybe;
          }
        }
      }
    } else {
      extracted = parseMapFeaturesFromJson(block.result, block.name, block.call_id, block.args);
    }

    mapFeaturesBlockCache.set(block, extracted);
    if (extracted.length > 0) collected.push(...extracted);
  }
  return collected.length > 0 ? dedupeMapFeatures(collected) : EMPTY_MAP_FEATURES;
}

export function featuredMapFeatures(
  features: MapFeature[],
  limit: number = FEATURED_MAP_LIMIT,
): MapFeature[] {
  return features.slice(0, Math.max(0, limit));
}

export function extractMapFeaturesFromEntries(
  entries: Array<{ type?: string; blocks?: TurnBlock[] }>,
): MapFeature[] {
  const collected: MapFeature[] = [];
  for (const entry of entries) {
    if (entry.type !== 'turn' || !entry.blocks) continue;
    collected.push(...extractMapFeaturesFromBlocks(entry.blocks));
  }
  return dedupeMapFeatures(collected);
}
