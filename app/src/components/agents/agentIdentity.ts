/**
 * Deterministic visual identity helpers for saved Agents and multi-agent Channels.
 *
 * Replaces generic robot icons with clean typographic monograms, curated neutral-safe
 * accents, and sanitized single-line previews (stripping raw `<think>` blocks).
 */

const AGENT_PALETTE = [
  "#2563eb", // cobalt
  "#0d9488", // teal
  "#7c3aed", // violet
  "#d97706", // amber
  "#059669", // emerald
  "#db2777", // rose
  "#4f46e5", // indigo
  "#c2410c", // terracotta
] as const;

const CJK_RE = /[\u3040-\u30ff\u3400-\u4dbf\u4e00-\u9fff\uac00-\ud7af]/;

function hashName(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

/**
 * Return a crisp 1-2 character typographic monogram for an agent name.
 * - CJK names -> first visible character ("差评分析师" -> "差")
 * - Multi-word Latin names -> 2 initials ("Filings Analyst" -> "FA")
 * - Single-word Latin names -> 1 uppercase initial ("coder" -> "C")
 */
export function agentMonogram(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "A";
  const chars = Array.from(trimmed);
  if (CJK_RE.test(chars[0])) {
    return chars[0];
  }
  const words = trimmed
    .split(/[\s_\-./]+/)
    .map((w) => w.trim())
    .filter(Boolean);
  if (words.length >= 2) {
    const first = Array.from(words[0])[0] ?? "";
    const second = Array.from(words[1])[0] ?? "";
    return `${first}${second}`.toUpperCase();
  }
  return (chars[0] ?? "A").toUpperCase();
}

/**
 * Pick a consistent, calm accent color for an agent. Respects an explicit
 * custom color on the agent definition; otherwise hashes the agent name into
 * the curated palette so sibling agents are immediately distinguishable.
 */
export function resolveAgentColor(name: string, explicitColor?: string | null): string {
  const cleaned = explicitColor?.trim();
  if (cleaned) return cleaned;
  const key = name.trim().toLowerCase() || "agent";
  return AGENT_PALETTE[hashName(key) % AGENT_PALETTE.length];
}

/** Compact model label for metadata badges ("nvidia/nemotron-3.5-lightning" -> "nemotron-3.5-lightning"). */
export function shortModelLabel(model?: string | null): string {
  const raw = model?.trim();
  if (!raw) return "Default model";
  const parts = raw.split("/").filter(Boolean);
  return parts[parts.length - 1] ?? raw;
}

/**
 * Clean sidebar/list message previews by removing internal `<think>...</think>`
 * blocks (including unclosed streaming `<think>` tags) and inline Markdown syntax
 * before truncating.
 */
export function cleanSidebarPreview(raw: string, max = 44): string {
  if (!raw) return "";
  // Strip closed <think>...</think> blocks first, then any trailing unclosed <think>...
  const withoutClosed = raw.replace(/<think\b[^>]*>[\s\S]*?<\/think>/gi, " ");
  const withoutUnclosed = withoutClosed.replace(/<think\b[^>]*>[\s\S]*$/gi, " ");
  const plain = withoutUnclosed
    // Remove fenced code block markers
    .replace(/```[^\n]*\n?/g, " ")
    // Strip leading heading / blockquote / list markers per line
    .replace(/^[ \t]*(?:#{1,6}\s+|>\s+|[-*+]\s+)/gm, "")
    // Markdown images & links -> visible label
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    // Inline code
    .replace(/`([^`]+)`/g, "$1")
    // Bold, strikethrough, and italic without mangling snake_case identifiers
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/(^|[^\w])__([^_]+)__(?=[^\w]|$)/g, "$1$2")
    .replace(/~~([^~]+)~~/g, "$1")
    .replace(/(^|[^\w*])\*([^\s*][^*]*?)\*(?=[^\w*]|$)/g, "$1$2");
  const compact = plain.replace(/\s+/g, " ").trim();
  if (!compact) return "";
  if (compact.length <= max) return compact;
  return `${compact.slice(0, max - 1)}…`;
}
