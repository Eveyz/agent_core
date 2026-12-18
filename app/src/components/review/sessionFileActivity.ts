import type { ChatEntry } from '../../features/chat/types';
import {
  basename,
  parseUnifiedDiff,
  parseEditSummary,
  type DiffRow,
} from '../chat/turnHelpers';

export interface ModifiedFileRecord {
  path: string;
  name: string;
  result: string;
  additions: number;
  deletions: number;
  diffRows: DiffRow[];
}

const FILE_EDIT_TOOLS = new Set([
  'edit_file',
  'replace_file_content',
  'multi_replace_file_content',
  'write_to_file',
  'edit',
  'write_file',
]);

function parseToolArgs(rawArgs: unknown): Record<string, unknown> {
  if (typeof rawArgs === 'string') {
    try {
      const parsed = JSON.parse(rawArgs);
      return parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : {};
    } catch {
      return {};
    }
  }
  return rawArgs && typeof rawArgs === 'object' ? (rawArgs as Record<string, unknown>) : {};
}

// Bounded cache keyed by `(path, result)` so unrelated tool calls preserve
// referential identity of `diffRows` and keep `memo(FileDiffViewer)` intact.
const MAX_DIFF_CACHE = 256;
const parsedDiffCache = new Map<
  string,
  { diffRows: DiffRow[]; additions: number; deletions: number }
>();

function getParsedDiff(
  cacheKey: string,
  result: string,
  argsContent?: string,
): { diffRows: DiffRow[]; additions: number; deletions: number } {
  const hit = parsedDiffCache.get(cacheKey);
  if (hit) {
    parsedDiffCache.delete(cacheKey);
    parsedDiffCache.set(cacheKey, hit);
    return hit;
  }

  const diffStart = result.indexOf('--- ');
  const diffRows = parseUnifiedDiff(diffStart !== -1 ? result.slice(diffStart) : result);

  let additions = 0;
  let deletions = 0;
  for (let i = 0; i < diffRows.length; i++) {
    if (diffRows[i].type === 'add') additions += 1;
    else if (diffRows[i].type === 'del') deletions += 1;
  }

  if (additions === 0 && deletions === 0) {
    const summary = parseEditSummary(result);
    if (summary) {
      additions = summary.additions;
      deletions = summary.deletions;
    } else if (argsContent) {
      additions = argsContent.split('\n').length;
      deletions = 0;
    } else if (result.includes('Successfully wrote')) {
      additions = 1;
      deletions = 0;
    }
  }

  const value = { diffRows, additions, deletions };
  if (parsedDiffCache.size >= MAX_DIFF_CACHE) {
    const oldest = parsedDiffCache.keys().next().value;
    if (oldest !== undefined) parsedDiffCache.delete(oldest);
  }
  parsedDiffCache.set(cacheKey, value);
  return value;
}

/** Shared extractor for modified files across OverviewTab & ReviewTab. */
export function extractModifiedFiles(entries: ChatEntry[]): ModifiedFileRecord[] {
  const files = new Map<string, { result: string; argsContent?: string }>();

  for (const entry of entries) {
    if (entry.type !== 'turn' || !entry.blocks) continue;
    for (const block of entry.blocks) {
      if (block.type !== 'tool' || block.is_error || !block.result) continue;
      if (!FILE_EDIT_TOOLS.has(block.name)) continue;
      const args = parseToolArgs(block.args);
      const path = (args.file_path || args.TargetFile || args.path) as string | undefined;
      if (path) {
        files.set(path, {
          result: block.result,
          argsContent: typeof args.content === 'string' ? args.content : undefined,
        });
      }
    }
  }

  const output: ModifiedFileRecord[] = [];
  for (const [path, data] of files.entries()) {
    const cacheKey = `${path}\0${data.result}`;
    const parsed = getParsedDiff(cacheKey, data.result, data.argsContent);
    output.push({
      path,
      name: basename(path),
      result: data.result,
      additions: parsed.additions,
      deletions: parsed.deletions,
      diffRows: parsed.diffRows,
    });
  }
  return output;
}
