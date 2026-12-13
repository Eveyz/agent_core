import { useState, useMemo, useEffect, useCallback, memo } from 'react';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import { getToolIcon } from './toolIcons';
import { basename, parseEditSummary, parseUnifiedDiff } from './turnHelpers';
import {
  CollapsibleRegion,
  handleDisclosureKeyDown,
  useCollapsiblePresence,
} from './CollapsiblePanel';

const EditFileWidget = memo(function EditFileWidget({
  args,
  result,
  active,
  is_error,
}: {
  args?: unknown;
  result?: string;
  active?: boolean;
  is_error?: boolean;
}) {
  const [collapsed, setCollapsed] = useState(!active);

  useEffect(() => {
    setCollapsed(!active);
  }, [active]);

  const filePath = (args as Record<string, unknown> | undefined)?.file_path as string | undefined;
  const fileName = filePath ? basename(filePath) : 'file';

  const summary = useMemo(() => (result ? parseEditSummary(result) : null), [result]);
  const hasDiff = Boolean(result && result.includes('--- '));
  const canExpand = !active && !is_error && hasDiff;
  const bodyPresence = useCollapsiblePresence(!collapsed && hasDiff);
  const diffRows = useMemo(() => {
    if (!bodyPresence.mounted || !result) return [];
    // The diff starts after the summary line.
    const diffStart = result.indexOf('--- ');
    if (diffStart === -1) return [];
    return parseUnifiedDiff(result.slice(diffStart));
  }, [bodyPresence.mounted, result]);

  const toggleCollapsed = useCallback(() => {
    if (!active) setCollapsed((c) => !c);
  }, [active]);

  const range = useMemo(() => {
    if (!summary) return null;
    return summary.start === summary.end ? `L${summary.start}` : `L${summary.start}–L${summary.end}`;
  }, [summary]);

  const labelPrefix = active ? 'Editing' : is_error ? 'Edit failed:' : 'Edited';
  const ToolIcon = getToolIcon('edit');

  return (
    <div className="step-block edit-file-block">
      <div
        className={`step-row ${active ? 'step-row-active' : ''} ${is_error ? 'step-row-error' : ''} ${active ? 'step-row-default' : 'step-row-pointer'}`}
        role={canExpand ? 'button' : undefined}
        tabIndex={canExpand ? 0 : undefined}
        aria-expanded={canExpand ? !collapsed : undefined}
        onClick={toggleCollapsed}
        onKeyDown={canExpand ? (e) => handleDisclosureKeyDown(e, toggleCollapsed) : undefined}
      >
        <ToolIcon size={13} className="step-icon tool-icon-margin" color={is_error ? 'var(--danger)' : 'var(--text-muted)'} />
        <span className="step-label edit-file-label">
          {labelPrefix} <span className="edit-file-name">{fileName}</span>
          {range && <span className="edit-file-range"> · {range}</span>}
          {summary && (
            <span className="edit-file-stats">
              {' '}(<span className="stat-add">+{summary.additions}</span> <span className="stat-del">−{summary.deletions}</span>)
            </span>
          )}
        </span>
        {canExpand && (
          <ChevronRightIcon
            size={12}
            aria-hidden="true"
            className={`step-chevron${!collapsed ? ' is-open' : ''}`}
          />
        )}
      </div>
      <CollapsibleRegion presence={bodyPresence}>
        {() =>
          diffRows.length > 0 ? (
            <div className="edit-diff-body">
              <div className="edit-diff-path">{filePath}</div>
              <div className="edit-diff-table">
                {diffRows.map((row, idx) => (
                  <div key={idx} className={`diff-row diff-${row.type}`}>
                    <span className="diff-lineno diff-old">{row.oldLineNo ?? ''}</span>
                    <span className="diff-linecontent diff-old-content">
                      {row.type === 'add' ? '' : row.oldText}
                    </span>
                    <span className="diff-lineno diff-new">{row.newLineNo ?? ''}</span>
                    <span className="diff-linecontent diff-new-content">
                      {row.type === 'del' ? '' : row.newText}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ) : null
        }
      </CollapsibleRegion>
    </div>
  );
});

export default EditFileWidget;
