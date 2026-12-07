export interface FormattedModelDisplay {
  /** Short, human-scannable model name (e.g. "nemotron-3-ultra-550b-a55b"). */
  label: string;
  /** Provider key prefix if present (e.g. "nividia" or "openrouter"). */
  provider?: string;
  /** Clean full tooltip showing provider and model without redundant stuttering. */
  tooltip: string;
}

/**
 * Format a composite model reference like "nividia/nvidia/nemotron-3-ultra-550b-a55b"
 * or "openrouter/anthropic/claude-sonnet-4" into a clean display label + tooltip.
 *
 * Always strips the leading provider key and any upstream org namespace from the
 * inline label so users never see duplicated segments like "nividia/nvidia/...".
 */
export function formatModelDisplay(raw?: string | null): FormattedModelDisplay | null {
  const trimmed = raw?.trim();
  if (!trimmed) return null;

  const parts = trimmed.split('/').map((p) => p.trim()).filter(Boolean);
  if (parts.length === 0) return null;

  if (parts.length === 1) {
    return {
      label: parts[0],
      tooltip: parts[0],
    };
  }

  const provider = parts[0];
  const rest = parts.slice(1);
  const label = rest[rest.length - 1];
  const modelRef = rest.join('/');

  return {
    label,
    provider,
    tooltip: `${modelRef} (${provider})`,
  };
}
