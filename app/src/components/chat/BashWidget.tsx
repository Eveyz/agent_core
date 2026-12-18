import React, { useState, useEffect, memo, useCallback, useMemo } from 'react';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import WrapTextIcon from 'lucide-react/dist/esm/icons/wrap-text.mjs';
import { getToolIcon } from './toolIcons';
import { useCopyFeedback } from '../../hooks/useCopyFeedback';
import { getCachedHighlightedCode, highlightCodeCancellable } from './codeHighlighting';
import {
  CollapsibleRegion,
  handleDisclosureKeyDown,
  useCollapsiblePresence,
} from './CollapsiblePanel';

// Hoisted regex constants (avoid re-compiling inside hot per-line / per-frame loops)
const ANSI_REGEX = /[\u001b\u009b][[()#;?]*(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-ORZcf-nqry=><]/g;
const PS_CMD_RE = /^\s*(pwsh|powershell)(\.exe)?\b/i;
const PS_EXT_RE = /\.(ps1|psm1)\b/i;
const PS_VERB_RE = /\b(Get|Set|New|Remove|Add|Clear|Write|Import|Export|Select|Where|ForEach|Invoke|Start|Stop|Out|ConvertTo|ConvertFrom)-[A-Za-z]/;
const PS_IDIOM_RE = /\$_\b|\$PSVersionTable\b|\$env:[A-Za-z]|-eq\b|-ne\b|-gt\b|-lt\b|-like\b|-match\b|Out-Null|Out-File|ForEach-Object|Where-Object/;
const EXIT_CODE_RE = /\[exit code:\s*(-?\d+)\]\s*$/m;
const EXIT_CODE_STRIP_RE = /\n?\[exit code:\s*-?\d+\]\s*$/m;
const STDERR_TYPO_RE = /\n--- stderr-+\n/g;
const STDERR_SPLIT_RE = /\n--- stderr ---\n/;
const SEP_LINE_RE = /^(?:-{2,}\s*\w|-{3,}|={3,})/;
const ERROR_PREFIX_RE = /^(Traceback|Exception|Error|Fatal|panic:|FAILED|FAIL:)/i;
const ERROR_TYPE_RE = /^\w*(Error|Exception|Panic):/;
const STDERR_ERROR_RE = /error|failed|fatal/i;
const WARN_LINE_RE = /^(warning|warn)\b/i;
const WARN_UPPER_RE = /\bWARN\b/;
const META_PY_RE = /^\s*File ".+", line \d+/;
const META_JS_RE = /^\s+at\s+\S+/;

const LIVE_TAIL_WINDOW_CHARS = 16_000;
const LIVE_MAX_RENDER_LINES = 200;
const COMPLETED_MAX_RENDER_LINES = 400;

function cleanTerminalOutput(text: string): string {
  if (!text) return '';

  // 1. Strip ANSI escape codes (fast path when no ESC/CSI byte present)
  let cleaned =
    text.includes('\u001b') || text.includes('\u009b')
      ? text.replace(ANSI_REGEX, '')
      : text;

  // 2. Normalize \r\n to \n. After this, any remaining \r is a standalone carriage return.
  if (cleaned.includes('\r')) {
    cleaned = cleaned.replace(/\r\n/g, '\n');
  }

  // Fast path: 95%+ of shell output has no standalone \r or backspace.
  if (!cleaned.includes('\r') && !cleaned.includes('\x08')) {
    return cleaned;
  }

  // 3. Process carriage returns (\r) and backspaces (\x08) line by line
  const lines = cleaned.split('\n');
  const processedLines = lines.map(line => {
    if (!line.includes('\r') && !line.includes('\x08')) {
      return line;
    }

    const chars: string[] = [];
    let cursor = 0;

    for (let i = 0; i < line.length; i++) {
      const char = line[i];
      if (char === '\r') {
        cursor = 0;
      } else if (char === '\x08') {
        if (cursor > 0) {
          cursor--;
        }
      } else {
        chars[cursor] = char;
        cursor++;
      }
    }

    for (let i = 0; i < chars.length; i++) {
      if (chars[i] === undefined) {
        chars[i] = ' ';
      }
    }

    return chars.join('');
  });

  return processedLines.join('\n');
}

/** Heuristic: PowerShell vs bash for syntax highlighting. */
function detectShellLanguage(command: string): 'bash' | 'powershell' {
  const c = command.trim();
  if (!c) return 'bash';
  if (PS_CMD_RE.test(c)) return 'powershell';
  if (PS_EXT_RE.test(c)) return 'powershell';
  if (PS_VERB_RE.test(c)) return 'powershell';
  if (PS_IDIOM_RE.test(c)) return 'powershell';
  return 'bash';
}

/** Parse trailing `[exit code: N]` from shell tool output. */
function parseExitCode(result: string): number | null {
  const match = result.match(EXIT_CODE_RE);
  if (!match) return null;
  const code = Number(match[1]);
  return Number.isFinite(code) ? code : null;
}

type ShellStream = 'stdout' | 'stderr';

interface ShellOutputSection {
  stream: ShellStream;
  text: string;
}

/** Split tool output into stdout / stderr; drop the exit-code trailer (shown in status). */
function parseShellOutputSections(text: string): ShellOutputSection[] {
  if (!text) return [];

  let body = text.replace(EXIT_CODE_STRIP_RE, '');
  if (body.includes('--- stderr')) {
    body = body.replace(STDERR_TYPO_RE, '\n--- stderr ---\n');
  }

  const parts = body.split(STDERR_SPLIT_RE);
  const sections: ShellOutputSection[] = [];

  const stdout = (parts[0] ?? '').replace(/^\n+/, '').replace(/\n+$/, '');
  if (stdout) sections.push({ stream: 'stdout', text: stdout });

  if (parts.length > 1) {
    const stderr = parts.slice(1).join('\n--- stderr ---\n').replace(/^\n+/, '').replace(/\n+$/, '');
    if (stderr) sections.push({ stream: 'stderr', text: stderr });
  }

  return sections;
}

type LineTone = 'default' | 'error' | 'warn' | 'meta' | 'sep';

function classifyOutputLine(line: string, stream: ShellStream): LineTone {
  const t = line.trim();
  if (!t) return 'default';
  if (SEP_LINE_RE.test(t)) return 'sep';
  if (
    ERROR_PREFIX_RE.test(t) ||
    ERROR_TYPE_RE.test(t) ||
    (stream === 'stderr' && t.length < 200 && STDERR_ERROR_RE.test(t))
  ) {
    return 'error';
  }
  if (WARN_LINE_RE.test(t) || WARN_UPPER_RE.test(t)) return 'warn';
  if (META_PY_RE.test(line) || META_JS_RE.test(line)) return 'meta';
  return 'default';
}

const ShellOutputBody = memo(function ShellOutputBody({
  sections,
  wrapLines,
  maxLines,
  onShowAll,
}: {
  sections: ShellOutputSection[];
  wrapLines: boolean;
  maxLines: number | null;
  onShowAll?: () => void;
}) {
  // Memoize line splitting and tone classification separately from `wrapLines`
  // so toggling line-wrap never re-splits or re-runs 8 regexes per line.
  const classifiedSections = useMemo(
    () =>
      sections.map((section) => {
        const allLines = section.text.split('\n');
        const hiddenCount =
          maxLines !== null && allLines.length > maxLines
            ? allLines.length - maxLines
            : 0;
        const visibleLines = hiddenCount > 0 ? allLines.slice(hiddenCount) : allLines;
        return {
          stream: section.stream,
          hiddenCount,
          lines: visibleLines.map((line) => ({
            line,
            tone: classifyOutputLine(line, section.stream),
          })),
        };
      }),
    [sections, maxLines],
  );

  if (classifiedSections.length === 0) {
    return (
      <pre className={`bash-details-output ${wrapLines ? 'bash-details-output-wrap' : 'bash-details-output-scroll'}`} />
    );
  }

  return (
    <>
      {classifiedSections.map((section, idx) => (
        <div key={`${section.stream}-${idx}`} className={`bash-stream bash-stream-${section.stream}`}>
          {classifiedSections.length > 1 && (
            <div className="bash-stream-label">{section.stream}</div>
          )}
          {section.hiddenCount > 0 && onShowAll && (
            <button
              type="button"
              className="progress-expand-btn"
              onClick={(e) => {
                e.stopPropagation();
                onShowAll();
              }}
              style={{ marginBottom: 4 }}
            >
              Show {section.hiddenCount} earlier lines
            </button>
          )}
          <pre
            className={`bash-details-output ${wrapLines ? 'bash-details-output-wrap' : 'bash-details-output-scroll'}`}
          >
            {section.lines.map(({ line, tone }, lineIdx) => (
              <span key={section.hiddenCount + lineIdx} className={`bash-line bash-line-${tone}`}>
                {line}
                {lineIdx < section.lines.length - 1 ? '\n' : null}
              </span>
            ))}
          </pre>
        </div>
      ))}
    </>
  );
});

const BashWidget = memo(function BashWidget({
  args,
  result,
  active,
  is_error,
  name,
}: {
  args?: unknown;
  result?: string;
  active?: boolean;
  is_error?: boolean;
  name?: string;
}) {
  const [collapsed, setCollapsed] = useState(!active);
  const { copied, copy } = useCopyFeedback(2000);
  const [wrapLines, setWrapLines] = useState(false);
  const [showAllLines, setShowAllLines] = useState(false);
  const [asyncCommandHtml, setAsyncCommandHtml] = useState<{ key: string; html: string } | null>(null);
  const bodyPresence = useCollapsiblePresence(!collapsed);
  const showDetails = bodyPresence.mounted;

  // During active streaming, bound ANSI cleaning + DOM diffing to a sliding
  // tail window unless the user explicitly expands full output.
  const cleanedResult = useMemo(() => {
    if (!showDetails || !result) return '';
    if (active && !showAllLines && result.length > LIVE_TAIL_WINDOW_CHARS) {
      const sliced = result.slice(-LIVE_TAIL_WINDOW_CHARS);
      const firstNewline = sliced.indexOf('\n');
      return cleanTerminalOutput(firstNewline >= 0 ? sliced.slice(firstNewline + 1) : sliced);
    }
    return cleanTerminalOutput(result);
  }, [active, showDetails, result, showAllLines]);

  const maxRenderLines = showAllLines
    ? null
    : active
      ? LIVE_MAX_RENDER_LINES
      : COMPLETED_MAX_RENDER_LINES;
  const handleShowAllLines = useCallback(() => setShowAllLines(true), []);

  const exitCode = useMemo(() => {
    if (!result) return null;
    // Fast path when collapsed: exit code footer lives in the last few hundred chars.
    const probe = !showDetails ? cleanTerminalOutput(result.slice(-512)) : cleanedResult;
    return parseExitCode(probe);
  }, [showDetails, result, cleanedResult]);
  const failed = Boolean(is_error) || (exitCode !== null && exitCode !== 0);
  const outputSections = useMemo(
    () => (!showDetails ? [] : parseShellOutputSections(cleanedResult)),
    [showDetails, cleanedResult],
  );

  const toolName = name || 'shell';
  const { command, customLabel } = useMemo(() => {
    const rec = args as Record<string, unknown> | undefined;
    let cmd = (rec?.command as string) || '';
    let label: React.ReactNode = null;
    if (!cmd) {
      if (toolName === 'grep_search' || toolName === 'grep') {
        const q = (rec?.Query || rec?.query || rec?.pattern || '') as string;
        const p = (rec?.SearchPath || rec?.search_path || rec?.path || '') as string;
        cmd = `grep "${q}" ${p}`;
        const basename = p ? p.split('/').pop() : 'files';
        label = (
          <>
            {active ? 'Searching' : 'Searched'} <span className="bash-command">{basename}</span>
          </>
        );
      } else if (toolName.includes('glob') || toolName.includes('find')) {
        const pat = (rec?.Pattern || rec?.pattern || '') as string;
        const p = (rec?.SearchPath || rec?.search_path || rec?.path || rec?.dir || '') as string;
        cmd = `find ${p} -name "${pat}"`;
        const basename = p ? p.split('/').pop() : 'directory';
        label = (
          <>
            {active ? 'Exploring' : 'Explored'} <span className="bash-command">{basename}</span>
          </>
        );
      } else {
        cmd = typeof args === 'string' ? args : JSON.stringify(args) ?? '';
      }
    }
    return { command: cmd, customLabel: label };
  }, [args, toolName, active]);

  const shellLang = useMemo(() => detectShellLanguage(command), [command]);
  const shellLabel = shellLang === 'powershell' ? 'PowerShell' : 'Bash';
  const shellPrompt = shellLang === 'powershell' ? 'PS> ' : '$ ';

  const highlightKey = `${shellLang}:${command}`;
  const cachedCommandHtml = useMemo(
    () => (showDetails && command ? getCachedHighlightedCode(command, shellLang) : undefined),
    [showDetails, command, shellLang],
  );
  const commandHtml =
    cachedCommandHtml ??
    (asyncCommandHtml?.key === highlightKey ? asyncCommandHtml.html : '');

  useEffect(() => {
    if (!showDetails || !command || cachedCommandHtml !== undefined) {
      return;
    }
    let mounted = true;
    const job = highlightCodeCancellable(command, shellLang);
    job.promise.then((html) => {
      if (mounted) setAsyncCommandHtml({ key: highlightKey, html });
    });
    return () => {
      mounted = false;
      job.cancel();
    };
  }, [showDetails, command, shellLang, cachedCommandHtml, highlightKey]);

  const displayCommand = command.length > 50 ? command.substring(0, 50) + '...' : command;

  const labelPrefix = active ? 'Running' : 'Ran';
  const ToolIcon = getToolIcon(toolName);

  const toggleCollapsed = useCallback(() => setCollapsed((c) => !c), []);

  const handleCopy = (e: React.MouseEvent) => {
    e.stopPropagation();
    const text =
      !showDetails || (active && !showAllLines && (result?.length ?? 0) > LIVE_TAIL_WINDOW_CHARS)
        ? cleanTerminalOutput(result || '')
        : cleanedResult;
    void copy(text || '');
  };

  return (
    <div className="step-block bash-block">
      <div
        className={`step-row ${active ? 'step-row-active' : ''} ${failed ? 'step-row-error' : ''} step-row-pointer`}
        role="button"
        tabIndex={0}
        aria-expanded={!collapsed}
        onClick={toggleCollapsed}
        onKeyDown={(e) => handleDisclosureKeyDown(e, toggleCollapsed)}
      >
        <ToolIcon size={13} className="step-icon tool-icon-margin" color={failed ? 'var(--danger)' : 'var(--text-muted)'} />
        <span className="step-label bash-label">
          {customLabel ? (
            customLabel
          ) : (
            <>{labelPrefix} <span className="bash-command">{displayCommand}</span></>
          )}
        </span>
        <div className="tool-controls-flex">
          <ChevronRightIcon
            size={12}
            aria-hidden="true"
            className={`step-chevron${!collapsed ? ' is-open' : ''}`}
          />
        </div>
      </div>
      <CollapsibleRegion presence={bodyPresence}>
        {() => (
          <div className={`bash-details-wrapper ${failed ? 'bash-details-wrapper-fail' : ''}`}>
          <div className="bash-details-header">
            <span className="bash-details-header-label">{shellLabel}</span>
            <div className="bash-details-header-actions">
              {!active && (
                <span
                  className={`bash-details-status-chip ${failed ? 'bash-details-status-fail' : 'bash-details-status-ok'}`}
                >
                  {failed ? (
                    exitCode !== null ? `Fail · ${exitCode}` : 'Fail'
                  ) : (
                    <>
                      <CheckIcon size={11} strokeWidth={2.5} />
                      Success
                    </>
                  )}
                </span>
              )}
              {result && (
                <>
                  <button
                    className="code-block-copy-btn bash-output-btn"
                    onClick={(e) => {
                      e.stopPropagation();
                      setWrapLines((w) => !w);
                    }}
                    title={wrapLines ? 'Unwrap lines' : 'Wrap lines'}
                    type="button"
                    data-active={wrapLines || undefined}
                  >
                    <WrapTextIcon size={13} />
                  </button>
                  <button
                    className="code-block-copy-btn bash-output-btn"
                    onClick={handleCopy}
                    title="Copy output"
                    type="button"
                  >
                    {copied ? <CheckIcon size={13} color="var(--success)" /> : <CopyIcon size={13} />}
                  </button>
                </>
              )}
            </div>
          </div>
          <div className="bash-details-body">
            <div className="bash-details-command">
              <span className="bash-prompt">{shellPrompt}</span>
              {commandHtml ? (
                <div
                  className="bash-details-command-code"
                  dangerouslySetInnerHTML={{ __html: commandHtml }}
                />
              ) : (
                <span className="bash-details-command-fallback">{command}</span>
              )}
            </div>
            {result && outputSections.length > 0 && (
              <div className="bash-details-output-wrapper">
                <div className={`bash-output-scroll-area ${wrapLines ? 'is-wrapping' : ''}`}>
                  <ShellOutputBody
                    sections={outputSections}
                    wrapLines={wrapLines}
                    maxLines={maxRenderLines}
                    onShowAll={handleShowAllLines}
                  />
                </div>
              </div>
            )}
          </div>
        </div>
        )}
      </CollapsibleRegion>
    </div>
  );
});

export default BashWidget;
