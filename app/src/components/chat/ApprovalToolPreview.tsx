import { memo, useMemo } from 'react';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import FileCodeIcon from 'lucide-react/dist/esm/icons/file-code.mjs';
import GlobeIcon from 'lucide-react/dist/esm/icons/globe.mjs';
import PlugIcon from 'lucide-react/dist/esm/icons/plug.mjs';
import TerminalIcon from 'lucide-react/dist/esm/icons/terminal.mjs';
import { useCopyFeedback } from '../../hooks/useCopyFeedback';
import { isMcpToolName, parseMcpToolName } from './turnHelpers';

function asRecord(input: unknown): Record<string, unknown> {
  if (input && typeof input === 'object' && !Array.isArray(input)) {
    return input as Record<string, unknown>;
  }
  if (typeof input === 'string') {
    try {
      const parsed = JSON.parse(input);
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        return parsed as Record<string, unknown>;
      }
    } catch {
      // Keep raw string fallback
    }
  }
  return {};
}

function getString(obj: Record<string, unknown>, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const val = obj[key];
    if (typeof val === 'string' && val.length > 0) return val;
  }
  return undefined;
}

function formatCompactValue(val: unknown): string {
  if (val === null || val === undefined) return 'null';
  if (typeof val === 'string') return val.length > 160 ? `${val.slice(0, 160)}…` : val;
  if (typeof val === 'number' || typeof val === 'boolean') return String(val);
  try {
    const json = JSON.stringify(val);
    return json.length > 160 ? `${json.slice(0, 160)}…` : json;
  } catch {
    return String(val);
  }
}

interface EditDiffSummary {
  filePath: string;
  oldLines: string[];
  newLines: string[];
  truncated: boolean;
}

function buildEditDiff(args: Record<string, unknown>): EditDiffSummary | null {
  const filePath = getString(args, 'file_path', 'path', 'TargetFile') ?? '';
  const oldStr = typeof args.old_string === 'string' ? args.old_string : undefined;
  const newStr = typeof args.new_string === 'string' ? args.new_string : undefined;
  if (oldStr === undefined && newStr === undefined) return null;
  const maxLines = 18;
  const rawOld = oldStr ? oldStr.split('\n') : [];
  const rawNew = newStr ? newStr.split('\n') : [];
  return {
    filePath,
    oldLines: rawOld.slice(0, maxLines),
    newLines: rawNew.slice(0, maxLines),
    truncated: rawOld.length > maxLines || rawNew.length > maxLines,
  };
}

export const ApprovalToolPreview = memo(function ApprovalToolPreview({
  toolName,
  toolInput,
}: {
  toolName: string;
  toolInput: unknown;
}) {
  const { copied, copy } = useCopyFeedback(1400);
  const args = useMemo(() => asRecord(toolInput), [toolInput]);

  // 1. Shell / Bash
  if (toolName === 'shell' || toolName === 'bash') {
    const command = getString(args, 'command', 'cmd') ?? '';
    const cwd = getString(args, 'working_dir', 'cwd');
    if (command) {
      return (
        <div className="perm-preview perm-preview-shell">
          <div className="perm-preview-bar">
            <span className="perm-preview-tag">
              <TerminalIcon size={12} aria-hidden="true" />
              <span>{cwd ? cwd : 'workspace'}</span>
            </span>
            <button
              type="button"
              className="perm-copy-btn"
              onClick={() => copy(command)}
              aria-label="Copy shell command"
            >
              {copied ? <CheckIcon size={12} aria-hidden="true" /> : <CopyIcon size={12} aria-hidden="true" />}
              <span>{copied ? 'Copied' : 'Copy'}</span>
            </button>
          </div>
          <pre className="perm-terminal-code">
            <code>
              <span className="perm-terminal-prompt" aria-hidden="true">$ </span>
              {command}
            </code>
          </pre>
        </div>
      );
    }
  }

  // 2. Edit (unified diff preview)
  if (toolName === 'edit') {
    const diff = buildEditDiff(args);
    if (diff) {
      return (
        <div className="perm-preview perm-preview-diff">
          <div className="perm-preview-bar">
            <span className="perm-preview-tag">
              <FileCodeIcon size={12} aria-hidden="true" />
              <span className="perm-filepath">{diff.filePath || 'file'}</span>
            </span>
            <span className="perm-diff-stats">
              <span className="perm-stat-del">-{diff.oldLines.length}</span>
              <span className="perm-stat-add">+{diff.newLines.length}</span>
            </span>
          </div>
          <div className="perm-diff-body" role="region" aria-label="File changes preview">
            {diff.oldLines.map((line, i) => (
              <div key={`del-${i}`} className="perm-diff-line perm-diff-del">
                <span className="perm-diff-gutter" aria-hidden="true">-</span>
                <span className="perm-diff-text">{line || ' '}</span>
              </div>
            ))}
            {diff.newLines.map((line, i) => (
              <div key={`add-${i}`} className="perm-diff-line perm-diff-add">
                <span className="perm-diff-gutter" aria-hidden="true">+</span>
                <span className="perm-diff-text">{line || ' '}</span>
              </div>
            ))}
            {diff.truncated && (
              <div className="perm-diff-more">Preview truncated — expand Raw JSON below for full diff</div>
            )}
          </div>
        </div>
      );
    }
  }

  // 3. Write file
  if (toolName === 'write_file' || toolName === 'write_to_file') {
    const path = getString(args, 'path', 'file_path', 'TargetFile') ?? '';
    const content = typeof args.content === 'string' ? args.content : '';
    const lines = content ? content.split('\n') : [];
    const previewLines = lines.slice(0, 14);
    if (path || content) {
      return (
        <div className="perm-preview perm-preview-diff">
          <div className="perm-preview-bar">
            <span className="perm-preview-tag">
              <FileCodeIcon size={12} aria-hidden="true" />
              <span className="perm-filepath">{path || 'new file'}</span>
            </span>
            <span className="perm-diff-stats">
              <span className="perm-stat-add">+{lines.length} lines</span>
            </span>
          </div>
          {previewLines.length > 0 && (
            <pre className="perm-code-block">
              <code>
                {previewLines.join('\n')}
                {lines.length > previewLines.length ? `\n… (${lines.length - previewLines.length} more lines)` : ''}
              </code>
            </pre>
          )}
        </div>
      );
    }
  }

  // 4. REPL
  if (toolName === 'repl') {
    const language = getString(args, 'language') ?? 'code';
    const interpreter = getString(args, 'interpreter');
    const code = getString(args, 'code') ?? '';
    return (
      <div className="perm-preview perm-preview-shell">
        <div className="perm-preview-bar">
          <span className="perm-preview-tag">
            <TerminalIcon size={12} aria-hidden="true" />
            <span>{language.toUpperCase()}</span>
            {interpreter && <span className="perm-subtle-pill">{interpreter}</span>}
          </span>
        </div>
        {code && (
          <pre className="perm-terminal-code">
            <code>{code}</code>
          </pre>
        )}
      </div>
    );
  }

  // 5. WebFetch
  if (toolName === 'webfetch') {
    const url = getString(args, 'url') ?? '';
    if (url) {
      return (
        <div className="perm-preview perm-preview-net">
          <div className="perm-preview-bar">
            <span className="perm-preview-tag">
              <GlobeIcon size={12} aria-hidden="true" />
              <span className="perm-http-method">GET</span>
              <span className="perm-url-text">{url}</span>
            </span>
          </div>
        </div>
      );
    }
  }

  // 6. MCP external tool
  if (isMcpToolName(toolName)) {
    const parsed = parseMcpToolName(toolName);
    const entries = Object.entries(args).filter(([k]) => !k.startsWith('_'));
    return (
      <div className="perm-preview perm-preview-mcp">
        <div className="perm-preview-bar">
          <span className="perm-preview-tag">
            <PlugIcon size={12} aria-hidden="true" />
            {parsed?.server && <span className="perm-mcp-server">{parsed.server}</span>}
            <span className="perm-filepath">{parsed?.tool ?? toolName}</span>
          </span>
          <span className="perm-subtle-pill">External MCP</span>
        </div>
        {entries.length > 0 && (
          <dl className="perm-kv-list">
            {entries.slice(0, 6).map(([k, v]) => (
              <div key={k} className="perm-kv-row">
                <dt>{k}</dt>
                <dd>{formatCompactValue(v)}</dd>
              </div>
            ))}
          </dl>
        )}
      </div>
    );
  }

  // 7. Skill script
  if (toolName === 'skill_run_script') {
    const skill = getString(args, 'skill') ?? '';
    const script = getString(args, 'script') ?? '';
    return (
      <div className="perm-preview perm-preview-shell">
        <div className="perm-preview-bar">
          <span className="perm-preview-tag">
            <TerminalIcon size={12} aria-hidden="true" />
            <span>{skill || 'skill'}</span>
            {script && <span className="perm-filepath">/ {script}</span>}
          </span>
        </div>
      </div>
    );
  }

  // Fallback structured args
  const fallbackText =
    typeof toolInput === 'string'
      ? toolInput
      : JSON.stringify(toolInput ?? {}, null, 2);
  return (
    <div className="approval-args">
      <pre>{fallbackText}</pre>
    </div>
  );
});
