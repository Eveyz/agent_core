import { useState, useMemo, useEffect, memo, useCallback } from 'react';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import { formatTime } from '../../utils/format';
import { MarkdownContent } from './MarkdownContent';
import { CodeBlock } from './CodeBlock';
import {
  CollapsibleRegion,
  handleDisclosureKeyDown,
  useCollapsiblePresence,
} from './CollapsiblePanel';
import { useTranslation } from 'react-i18next';
import { getToolIcon } from './toolIcons';
import { parseMcpToolName, progressiveToolVerbKey, basename as pathBasename } from './turnHelpers';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import CheckCircleIcon from 'lucide-react/dist/esm/icons/check-circle.mjs';
import CircleIcon from 'lucide-react/dist/esm/icons/circle.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import AlertCircleIcon from 'lucide-react/dist/esm/icons/alert-circle.mjs';
import './ToolBlockUI.css';

/** Returns pretty-printed JSON if `text` is a pure JSON value, else null. */
function tryFormatJson(text: string): string | null {
  const trimmed = text.trim();
  if (!(trimmed.startsWith('{') || trimmed.startsWith('['))) return null;
  try {
    return JSON.stringify(JSON.parse(trimmed), null, 2);
  } catch {
    return null;
  }
}

export interface ParsedTodoItem {
  id: string;
  status: 'completed' | 'in_progress' | 'blocked' | 'pending';
  description: string;
}

export interface ParsedTodoResult {
  headerMessage?: string;
  items: ParsedTodoItem[];
  summaryText?: string;
  totalCount: number;
  completedCount: number;
}

interface MemoryResult {
  id?: string;
  role?: string;
  importance?: number;
  created_at?: string;
  content?: string;
  text?: string;
  message?: string;
  metadata?: string;
}

export function parseTodoResult(result: string): ParsedTodoResult | null {
  if (!result) return null;
  
  const lines = result.split('\n');
  const items: ParsedTodoItem[] = [];
  let headerMessage = '';
  let summaryText = '';
  let inPlanSection = false;
  
  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    
    if (trimmed.startsWith('== Current Plan ==')) {
      inPlanSection = true;
      continue;
    }
    
    if (trimmed.startsWith('== Todo:')) {
      summaryText = trimmed.replace(/==/g, '').trim();
      inPlanSection = false;
      continue;
    }
    
    if (inPlanSection) {
      // e.g. [x] 1 completed: Search for stocks...
      const match = trimmed.match(/^(\[ \]|\[~\]|\[x\]|\[!\])\s+(\d+|\w+)\s+(pending|in_progress|completed|blocked):\s*(.*)$/);
      if (match) {
        items.push({
          id: match[2],
          status: match[3] as ParsedTodoItem['status'],
          description: match[4],
        });
      }
    } else if (!summaryText) {
      if (headerMessage) {
        headerMessage += '\n' + trimmed;
      } else {
        headerMessage = trimmed;
      }
    }
  }
  
  if (items.length === 0) return null;
  
  const completedCount = items.filter(i => i.status === 'completed').length;
  
  return {
    headerMessage,
    items,
    summaryText,
    totalCount: items.length,
    completedCount,
  };
}

function isRedundantTodoUpdateEcho(headerMessage?: string): boolean {
  if (!headerMessage) return false;
  const trimmed = headerMessage.trim();
  return /^Todo '[^']+': ".*" updated to \w+$/s.test(trimmed);
}

function todoStatusIcon(status: string) {
  switch (status) {
    case 'completed':
      return <CheckCircleIcon size={14} className="todo-icon todo-icon-completed" />;
    case 'in_progress':
      return <LoaderIcon size={14} className="todo-icon todo-icon-in-progress" />;
    case 'blocked':
      return <AlertCircleIcon size={14} className="todo-icon todo-icon-blocked" />;
    default:
      return <CircleIcon size={14} className="todo-icon todo-icon-pending" />;
  }
}

function MemorySearchResults({ result }: { result: string }) {
  const { t } = useTranslation();
  try {
    const parsed = JSON.parse(result);
    const results: MemoryResult[] = parsed.results || [];
    if (results.length === 0) return <div style={{ color: 'var(--text-muted)' }}>{t('chat.tools.noResults')}</div>;
    return (
      <div style={{ display: 'flex', flexDirection: 'column', gap: '8px' }}>
        {results.map((r, idx: number) => (
          <div key={r.id || idx} style={{ padding: '10px', background: 'var(--bg-secondary)', borderRadius: '6px', border: '1px solid var(--border-color)' }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: '11px', color: 'var(--text-muted)', marginBottom: '8px', borderBottom: '1px solid var(--border-color)', paddingBottom: '4px' }}>
              <span style={{ fontWeight: 600, textTransform: 'uppercase', color: 'var(--text-secondary)' }}>{r.role ? t(`chat.tools.${r.role.toLowerCase()}`, { defaultValue: r.role }) : t('chat.tools.memory')}</span>
              <div style={{ display: 'flex', gap: '12px' }}>
                {r.importance !== undefined && <span>{t('chat.tools.score')}: {typeof r.importance === 'number' ? r.importance.toFixed(2) : r.importance}</span>}
                {r.created_at && <span>{new Date(r.created_at).toLocaleString()}</span>}
              </div>
            </div>
            <div style={{ color: 'var(--text-primary)', whiteSpace: 'pre-wrap', wordBreak: 'break-word', lineHeight: '1.5' }}>{r.content || r.text || r.message}</div>
            {r.metadata && <div style={{ fontSize: '11px', color: 'var(--text-muted)', marginTop: '8px', background: 'var(--overlay-0_02)', padding: '6px', borderRadius: '4px', border: '1px solid var(--border-color)', fontFamily: 'monospace', whiteSpace: 'pre-wrap', wordBreak: 'break-all' }}>{r.metadata}</div>}
          </div>
        ))}
      </div>
    );
  } catch {
    return <MarkdownContent content={result} plainText={true} />;
  }
}

function TodoResultDisplay({ result }: { result: string }) {
  const { t } = useTranslation();
  if (result.trim().startsWith("No todo items.")) {
    return <div className="todo-tool-empty">{t('chat.tools.noTodoItems')}</div>;
  }
  const parsed = parseTodoResult(result);
  if (!parsed) return <MarkdownContent content={result} plainText={true} />;
  const showHeaderNote = Boolean(parsed.headerMessage && !isRedundantTodoUpdateEcho(parsed.headerMessage));
  return (
    <div className="todo-tool-card scrollable-markdown">
      {showHeaderNote && (
        <div className="todo-tool-note">{parsed.headerMessage}</div>
      )}
      <div className="todo-panel todo-panel-embedded">
        <div className="todo-header">
          <span className="todo-title">{t('chat.tools.currentPlan')}</span>
          <span className="todo-progress-text">{parsed.completedCount}/{parsed.totalCount}</span>
        </div>
        <div className="todo-progress-bar">
          <div className="todo-progress-fill" style={{ width: `${(parsed.completedCount / (parsed.totalCount || 1)) * 100}%` }} />
        </div>
        <ul className="todo-list">
          {parsed.items.map((item) => (
            <li key={item.id} className={`todo-item todo-item-${item.status}`}>
              {todoStatusIcon(item.status)}
              <span className="todo-desc">{item.description}</span>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}


const ToolBlockUI = memo(function ToolBlockUI({
  name,
  args,
  result,
  active,
  is_error,
  startTime,
  endTime,
  approvalStatus,
  phase,
  hint_path,
}: {
  name: string;
  args?: unknown;
  result?: string;
  active?: boolean;
  is_error?: boolean;
  startTime?: number;
  endTime?: number;
  approvalStatus?: 'approved' | 'denied';
  phase?: 'preparing' | 'running';
  hint_path?: string;
}) {
  const { t } = useTranslation();
  const isPreparing = phase === 'preparing';
  const isExpandable = !isPreparing && name !== 'write_file' && name !== 'write_to_file';
  const rowActive = Boolean(active || isPreparing);
  const [collapsed, setCollapsed] = useState(true);
  const [copied, setCopied] = useState(false);
  const bodyPresence = useCollapsiblePresence(!collapsed && isExpandable);

  const toggleCollapsed = useCallback(() => {
    if (isExpandable) setCollapsed((c) => !c);
  }, [isExpandable]);

  useEffect(() => {
    if (!active && is_error) {
      setCollapsed(false);
    }
  }, [active, is_error]);

  const handleCopy = useCallback(async (e: React.MouseEvent) => {
    e.stopPropagation();
    try {
      await navigator.clipboard.writeText(result || '');
      setCopied(true);
    } catch (error) {
      console.error('Failed to copy:', error);
    }
  }, [result]);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);

  const formattedArgs = useMemo(() => {
    if (!bodyPresence.mounted || !args) return '';
    if (typeof args === 'string') return args;
    try {
      return JSON.stringify(args, null, 2);
    } catch {
      return String(args);
    }
  }, [bodyPresence.mounted, args]);

  const displayLabel = useMemo(() => {
    // preparing = model still composing tool args; show the same progressive
    // verb users see while the tool runs (Editing/Writing/…), not "Preparing".
    const inProgress = active || phase === 'preparing';
    const hintOrArgPath =
      hint_path ||
      ((args as Record<string, unknown> | undefined)?.path as string | undefined) ||
      ((args as Record<string, unknown> | undefined)?.file_path as string | undefined) ||
      ((args as Record<string, unknown> | undefined)?.TargetFile as string | undefined);

    if (phase === 'preparing') {
      const verb = t(`chat.tools.verbs.${progressiveToolVerbKey(name || 'tool')}`);
      if (name === 'write_file' || name === 'write_to_file') {
        const file = hintOrArgPath ? pathBasename(hintOrArgPath) : '';
        return t('chat.tools.display.creatingFile', { basename: file });
      }
      if (hintOrArgPath) {
        const file = pathBasename(hintOrArgPath);
        if (name === 'edit') {
          return t('chat.tools.display.editingFile', { basename: file });
        }
        if (name === 'read_file') {
          return t('chat.tools.display.readingFile', { basename: file });
        }
        return t('chat.tools.display.callingNamedPath', { verb, basename: file });
      }
      if (name === 'edit') {
        return t('chat.tools.display.editingFile', { basename: '…' });
      }
      if (name === 'read_file') {
        return t('chat.tools.display.readingFile', { basename: '…' });
      }
      if (name && name !== 'tool') {
        if (name === 'shell' || name === 'bash') {
          return t('chat.tools.display.runningCommand');
        }
        if (name === 'grep' || name === 'grep_search') {
          return t('chat.tools.display.searchingGeneric');
        }
        if (name === 'glob' || name === 'glob_search') {
          return t('chat.tools.display.exploringGeneric');
        }
        return t('chat.tools.display.callingNamed', { verb, name });
      }
      return t('chat.tools.display.startingTool');
    }
    if (name === 'tavily_search') {
      const query = (args as Record<string, unknown> | undefined)?.query as string | undefined;
      if (query) return inProgress ? t('chat.tools.display.searching', { query }) : t('chat.tools.display.searched', { query });
    } else if (name === 'webfetch') {
      const url = (args as Record<string, unknown> | undefined)?.url as string | undefined;
      if (url) return inProgress ? t('chat.tools.display.fetching', { url }) : t('chat.tools.display.fetched', { url });
    } else if (name === 'write_file' || name === 'write_to_file') {
      const path = hintOrArgPath;
      if (path) {
        const file = pathBasename(path);
        return inProgress ? t('chat.tools.display.creatingFile', { basename: file }) : t('chat.tools.display.createdFile', { basename: file });
      }
      return inProgress ? t('chat.tools.display.creatingFile', { basename: '' }) : t('chat.tools.display.createdFile', { basename: '' });
    } else if (name === 'todo_write') {
      return t('chat.tools.display.createTaskList');
    } else if (name === 'todo_read') {
      return t('chat.tools.display.readTaskList');
    } else if (name === 'todo_update') {
      const id = (args as Record<string, unknown> | undefined)?.id as string | undefined;
      const status = (args as Record<string, unknown> | undefined)?.status as string | undefined;
      
      let desc = '';
      if (result) {
        const match = result.match(/Todo '.*?': "(.*?)" updated to/);
        if (match && match[1]) {
          desc = match[1];
        }
      }
      
      if (id && status) {
        if (desc) {
          const shortDesc = desc.length > 30 ? desc.substring(0, 30) + '...' : desc;
          return t('chat.tools.display.updateTaskWithDesc', { desc: shortDesc, status });
        }
        return t('chat.tools.display.updateTaskWithId', { id, status });
      }
      return t('chat.tools.display.updateTask');
    } else if (name === 'skill_load' || name === 'skill_reload') {
      const skillName = (args as Record<string, unknown> | undefined)?.name || (args as Record<string, unknown> | undefined)?.skill_name as string | undefined;
      const action = name === 'skill_load' ? t('sidebar.actions.load', { defaultValue: 'Load' }) : t('sidebar.actions.reload', { defaultValue: 'Reload' });
      if (skillName) {
        return inProgress ? t('chat.tools.display.skillActionName', { action, name: skillName }) : t('chat.tools.display.skillActionNameDone', { action, name: skillName });
      }
      return t('chat.tools.display.skillAction', { action });
    } else if (name === 'skill_deactivate') {
      const skillName = (args as Record<string, unknown> | undefined)?.name || (args as Record<string, unknown> | undefined)?.skill_name as string | undefined;
      if (skillName) {
        return inProgress ? t('chat.tools.display.deactivatingSkill', { name: skillName }) : t('chat.tools.display.deactivatedSkill', { name: skillName });
      }
      return t('chat.tools.display.deactivateSkill');
    } else if (name === 'archival_memory_search') {
      const query = (args as Record<string, unknown> | undefined)?.query as string | undefined;
      return query ? t('chat.tools.display.searchMemoryQuery', { query }) : t('chat.tools.display.searchMemory');
    } else if (name === 'conversation_search') {
      const query = (args as Record<string, unknown> | undefined)?.query as string | undefined;
      return query ? t('chat.tools.display.searchConversationQuery', { query }) : t('chat.tools.display.searchConversation');
    }
    const mcp = parseMcpToolName(name);
    if (mcp) {
      if (mcp.server) {
        return inProgress
          ? t('chat.tools.display.callingMcp', { server: mcp.server, tool: mcp.tool })
          : t('chat.tools.display.calledMcp', { server: mcp.server, tool: mcp.tool });
      }
      return inProgress
        ? t('chat.tools.display.callingMcpSimple', { tool: mcp.tool })
        : t('chat.tools.display.calledMcpSimple', { tool: mcp.tool });
    }
    return name;
  }, [name, args, active, result, t, phase, hint_path]);

  const isSearch = name === 'tavily_search' || name === 'webfetch';
  const hideInput = isSearch || name.startsWith('todo_') || name.startsWith('skill_') || name === 'archival_memory_search' || name === 'conversation_search';

  const jsonResult = useMemo(() => {
    if (!bodyPresence.mounted || !result || isSearch) return null;
    return tryFormatJson(result);
  }, [bodyPresence.mounted, result, isSearch]);

  const ToolIcon = getToolIcon(name);
  const isSearching = rowActive && (name === 'tavily_search' || name === 'webfetch');

  return (
    <div className="step-block">
      <div
        className={`step-row ${rowActive ? 'step-row-active' : ''} ${is_error ? 'step-row-error' : ''} ${isExpandable ? 'step-row-pointer' : 'step-row-default'}`}
        role={isExpandable ? 'button' : undefined}
        tabIndex={isExpandable ? 0 : undefined}
        aria-expanded={isExpandable ? !collapsed : undefined}
        onClick={toggleCollapsed}
        onKeyDown={isExpandable ? (e) => handleDisclosureKeyDown(e, toggleCollapsed) : undefined}
      >
        <ToolIcon
          size={13}
          className={`step-icon tool-icon-margin ${isSearching ? 'step-icon-searching' : ''}`}
          color={is_error ? 'var(--danger)' : 'var(--text-muted)'}
        />
        <span className="step-label tool-name tool-name-flex">
          <span>{displayLabel}</span>
          {startTime && endTime && (
            <span className="tool-time-muted">· {formatTime(endTime - startTime)}</span>
          )}
        </span>
        <div className="tool-controls-flex">
          {approvalStatus === 'approved' && (
            <span className="approval-status-badge status-approved approval-badge-style">{t('chat.tools.approved')}</span>
          )}
          {approvalStatus === 'denied' && (
            <span className="approval-status-badge status-denied approval-badge-style">{t('chat.tools.denied')}</span>
          )}
          {isExpandable && (
            <ChevronRightIcon
              size={12}
              aria-hidden="true"
              className={`step-chevron${!collapsed ? ' is-open' : ''}`}
            />
          )}
        </div>
      </div>
      <CollapsibleRegion presence={bodyPresence}>
        {() => (
          <div className="step-body">
          {formattedArgs && !hideInput && (
            <div className="tool-section">
              <div className="tool-io-panel">
                <div className="tool-io-header">
                  <span className="tool-io-label">{t('chat.tools.input')}</span>
                </div>
                <CodeBlock code={formattedArgs} language="json" className="tool-io-code" />
              </div>
            </div>
          )}
          {!active && (
            <div className="tool-section">
              {result ? (
                name === 'skill_load' ? (
                  <div className="tool-io-panel">
                    {!hideInput && (
                      <div className="tool-io-header">
                        <span className="tool-io-label">{t('chat.tools.output')}</span>
                      </div>
                    )}
                    <div className="tool-io-body" style={{ fontFamily: 'inherit' }}>
                      <div style={{ marginBottom: '8px', color: 'var(--text-primary)' }}><strong>{t('chat.tools.name')}:</strong> {((args as Record<string, unknown> | undefined)?.name as string) || ''}</div>
                      <div style={{ color: 'var(--text-muted)' }}><strong>{t('chat.tools.description')}:</strong> {result.match(/Description:\s*(.*?)\n/)?.[1]?.trim() || t('chat.tools.noDescription')}</div>
                    </div>
                  </div>
                ) : name === 'archival_memory_search' || name === 'conversation_search' ? (
                  <div className="tool-io-panel">
                    {!hideInput && (
                      <div className="tool-io-header">
                        <span className="tool-io-label">{t('chat.tools.output')}</span>
                      </div>
                    )}
                    <div className="tool-io-body" style={{ fontFamily: 'inherit' }}>
                      <MemorySearchResults result={result} />
                    </div>
                  </div>
                ) : name.startsWith('todo_') && parseTodoResult(result) ? (
                  <TodoResultDisplay result={result} />
                ) : (
                  <div className="tool-io-panel">
                    <div className="tool-io-header">
                      <span className="tool-io-label">{t('chat.tools.output')}</span>
                      <button
                        className="code-block-copy-btn"
                        onClick={handleCopy}
                        title={t('chat.tools.copyOutput')}
                        type="button"
                      >
                        {copied ? <CheckIcon size={14} color="var(--success)" /> : <CopyIcon size={14} />}
                      </button>
                    </div>
                    {jsonResult ? (
                      <CodeBlock code={jsonResult} language="json" className="tool-io-code" />
                    ) : (
                      <MarkdownContent
                        content={result}
                        className={`tool-io-body tool-result-content assistant-msg scrollable-markdown ${isSearch ? 'search-tool-result' : ''}`}
                        plainText={!isSearch}
                      />
                    )}
                  </div>
                )
              ) : (
                <div className="tool-no-output">{t('chat.tools.noOutput')}</div>
              )}
            </div>
          )}
        </div>
        )}
      </CollapsibleRegion>
    </div>
  );
});

export default ToolBlockUI;
