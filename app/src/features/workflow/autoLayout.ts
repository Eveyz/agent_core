import type { DraftStep } from './types';

export const NODE_CARD_WIDTH = 256;
export const NODE_CARD_HEIGHT = 104;
const HORIZONTAL_GAP = 64;
const VERTICAL_GAP = 72;

/**
 * Deterministic top-down hierarchical DAG layout for ADK Studio graphs.
 * Computes longest-path rank per step and centers sibling branches cleanly.
 */
export function computeAutoLayout(
  steps: DraftStep[],
): Record<string, { x: number; y: number }> {
  const positions: Record<string, { x: number; y: number }> = {};
  if (steps.length === 0) return positions;

  const keys = new Set(steps.map((s) => s.key));
  const depth = new Map<string, number>();
  for (const step of steps) {
    depth.set(step.key, 0);
  }

  for (let pass = 0; pass < steps.length; pass += 1) {
    let changed = false;
    for (const step of steps) {
      let maxParent = -1;
      for (const dep of step.after) {
        if (keys.has(dep)) {
          maxParent = Math.max(maxParent, depth.get(dep) ?? 0);
        }
      }
      const nextDepth = maxParent + 1;
      if (nextDepth > (depth.get(step.key) ?? 0)) {
        depth.set(step.key, nextDepth);
        changed = true;
      }
    }
    if (!changed) break;
  }

  const layers = new Map<number, DraftStep[]>();
  for (const step of steps) {
    const rank = depth.get(step.key) ?? 0;
    const list = layers.get(rank) ?? [];
    list.push(step);
    layers.set(rank, list);
  }

  const maxRank = Math.max(...layers.keys(), 0);
  for (let rank = 0; rank <= maxRank; rank += 1) {
    const row = layers.get(rank) ?? [];
    if (row.length === 0) continue;
    const totalWidth =
      row.length * NODE_CARD_WIDTH + (row.length - 1) * HORIZONTAL_GAP;
    const startX = -totalWidth / 2;
    row.forEach((step, idx) => {
      positions[step.key] = {
        x: Math.round(startX + idx * (NODE_CARD_WIDTH + HORIZONTAL_GAP)),
        y: Math.round(rank * (NODE_CARD_HEIGHT + VERTICAL_GAP)),
      };
    });
  }

  return positions;
}

/**
 * Turn a human-readable label (e.g. "Market Analyst") into a unique,
 * template-friendly step key (e.g. "market_analyst" or "market_analyst_2").
 */
export function slugifyStepKey(base: string, existingKeys: Set<string>): string {
  const cleaned = base
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '_')
    .replace(/^_+|_+$/g, '')
    .slice(0, 32);
  const root = cleaned || 'step';
  if (!existingKeys.has(root)) return root;
  let counter = 2;
  while (existingKeys.has(`${root}_${counter}`)) {
    counter += 1;
  }
  return `${root}_${counter}`;
}
