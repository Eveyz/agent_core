import { memo, useState, useMemo, useEffect, useCallback, useRef } from 'react';
import { useSelector, useStore } from 'react-redux';
import { useTranslation } from 'react-i18next';
import FileSearchIcon from 'lucide-react/dist/esm/icons/file-search.mjs';
import SearchIcon from 'lucide-react/dist/esm/icons/search.mjs';
import FoldVerticalIcon from 'lucide-react/dist/esm/icons/fold-vertical.mjs';
import UnfoldVerticalIcon from 'lucide-react/dist/esm/icons/unfold-vertical.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import LayersIcon from 'lucide-react/dist/esm/icons/layers.mjs';
import RefreshCwIcon from 'lucide-react/dist/esm/icons/refresh-cw.mjs';
import { invoke } from '@tauri-apps/api/core';
import { RootState } from '../../store';
import { selectStructureRevision } from '../../features/chat/selectors';
import type { ChatEntry } from '../../features/chat/types';
import {
  selectActiveSessionMeta,
  type ApplyBackReport,
  type WorkspaceDiffEntry,
} from '../../features/project/projectSlice';
import { getFileIcon } from '../../utils/fileIcons';
import { FileDiffViewer } from './FileDiffViewer';
import { extractModifiedFiles } from './sessionFileActivity';

const EMPTY_ENTRIES: ChatEntry[] = [];

export const ReviewTab = memo(function ReviewTab({
  focusFileRequest = null,
}: {
  focusFileRequest?: { filePath: string; seq: number } | null;
}) {
  const { t } = useTranslation();
  const [expandedFiles, setExpandedFiles] = useState<Set<string>>(() => new Set());
  const expandedFilesRef = useRef(expandedFiles);
  expandedFilesRef.current = expandedFiles;
  const [fileContents, setFileContents] = useState<Record<string, string>>({});
  const [jumpOpen, setJumpOpen] = useState(false);
  const [jumpQuery, setJumpQuery] = useState('');
  const jumpWrapRef = useRef<HTMLDivElement>(null);
  const jumpInputRef = useRef<HTMLInputElement>(null);
  const fileContentsRef = useRef(fileContents);
  fileContentsRef.current = fileContents;

  const store = useStore<RootState>();
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const activeSession = useSelector(selectActiveSessionMeta);
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.path : undefined;
  });
  const structureRevision = useSelector(selectStructureRevision);
  const entries = useMemo(
    () =>
      activeSessionId
        ? store.getState().chat.entries[activeSessionId] ?? EMPTY_ENTRIES
        : EMPTY_ENTRIES,
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [store, activeSessionId, structureRevision],
  );
  const isIsolatedSession = activeSession?.workspace_mode === 'isolated';

  const [isolatedChanges, setIsolatedChanges] = useState<WorkspaceDiffEntry[]>([]);
  const [loadingIsolated, setLoadingIsolated] = useState(false);
  const [applyingBack, setApplyingBack] = useState(false);
  const [applyStatus, setApplyStatus] = useState<string | null>(null);
  const [applyError, setApplyError] = useState<string | null>(null);

  const attemptedPathsRef = useRef<Set<string>>(new Set());
  const lastResultByPathRef = useRef<Map<string, string>>(new Map());
  const scrollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const isolatedReqSeqRef = useRef(0);

  // Reset cached contents when switching sessions so relative paths resolve cleanly.
  useEffect(() => {
    attemptedPathsRef.current.clear();
    lastResultByPathRef.current.clear();
    setFileContents({});
    setApplyStatus(null);
    setApplyError(null);
  }, [activeSessionId]);

  const refreshIsolatedChanges = useCallback(async () => {
    const seq = ++isolatedReqSeqRef.current;
    if (!activeSessionId || !isIsolatedSession) {
      setIsolatedChanges([]);
      setLoadingIsolated(false);
      return;
    }
    setLoadingIsolated(true);
    try {
      const diffs = await invoke<WorkspaceDiffEntry[]>('get_session_workspace_changes', {
        sessionId: activeSessionId,
      });
      if (isolatedReqSeqRef.current !== seq) return;
      setIsolatedChanges(Array.isArray(diffs) ? diffs : []);
    } catch {
      if (isolatedReqSeqRef.current !== seq) return;
      setIsolatedChanges([]);
    } finally {
      if (isolatedReqSeqRef.current === seq) {
        setLoadingIsolated(false);
      }
    }
  }, [activeSessionId, isIsolatedSession]);

  useEffect(() => {
    void refreshIsolatedChanges();
  }, [refreshIsolatedChanges, structureRevision]);

  const handleApplyBack = useCallback(async () => {
    if (!activeSessionId || applyingBack) return;
    setApplyingBack(true);
    setApplyStatus(null);
    setApplyError(null);
    try {
      const report = await invoke<ApplyBackReport>('apply_session_changes_back', {
        sessionId: activeSessionId,
      });
      setApplyStatus(report.summary);
      await refreshIsolatedChanges();
    } catch (err) {
      setApplyError(String(err));
    } finally {
      setApplyingBack(false);
    }
  }, [activeSessionId, applyingBack, refreshIsolatedChanges]);

  const fetchFileContent = useCallback(
    async (path: string) => {
      if (fileContentsRef.current[path] !== undefined || attemptedPathsRef.current.has(path)) {
        return;
      }
      attemptedPathsRef.current.add(path);
      try {
        const content = activeSessionId
          ? await invoke<string>('read_session_file', { sessionId: activeSessionId, path })
          : await invoke<string>('read_file', { path });
        setFileContents((prev) => ({ ...prev, [path]: content }));
      } catch (err) {
        console.error('Failed to read file for diff context:', err);
      }
    },
    [activeSessionId],
  );

  useEffect(() => {
    return () => {
      if (scrollTimerRef.current !== null) clearTimeout(scrollTimerRef.current);
    };
  }, []);

  const toggleFileExpanded = useCallback(
    (path: string) => {
      const willExpand = !expandedFilesRef.current.has(path);
      setExpandedFiles((prev) => {
        const next = new Set(prev);
        if (next.has(path)) next.delete(path);
        else next.add(path);
        return next;
      });
      if (willExpand && fileContentsRef.current[path] === undefined) {
        void fetchFileContent(path);
      }
    },
    [fetchFileContent],
  );

  const expandFileAndScroll = useCallback(
    (filePath: string) => {
      setExpandedFiles((prev) => {
        if (prev.has(filePath)) return prev;
        const next = new Set(prev);
        next.add(filePath);
        return next;
      });
      if (fileContentsRef.current[filePath] === undefined) {
        void fetchFileContent(filePath);
      }
      if (scrollTimerRef.current !== null) clearTimeout(scrollTimerRef.current);
      scrollTimerRef.current = setTimeout(() => {
        const element = document.getElementById(`review-file-${filePath}`);
        if (element) {
          element.scrollIntoView({ behavior: 'smooth', block: 'center' });
        }
      }, 150);
    },
    [fetchFileContent],
  );

  useEffect(() => {
    if (focusFileRequest?.filePath) {
      expandFileAndScroll(focusFileRequest.filePath);
    }
  }, [focusFileRequest, expandFileAndScroll]);

  useEffect(() => {
    if (!jumpOpen) return;
    jumpInputRef.current?.focus();
    const onMouseDown = (e: MouseEvent) => {
      if (jumpWrapRef.current && !jumpWrapRef.current.contains(e.target as Node)) {
        setJumpOpen(false);
        setJumpQuery('');
      }
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setJumpOpen(false);
        setJumpQuery('');
      }
    };
    document.addEventListener('mousedown', onMouseDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onMouseDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [jumpOpen]);

  const modifiedFiles = useMemo(() => extractModifiedFiles(entries), [entries]);

  // Invalidate cached full-file text whenever a file receives a newer edit so
  // expanded context gaps always reflect the latest file lines on disk.
  useEffect(() => {
    const stalePaths: string[] = [];
    for (const file of modifiedFiles) {
      const prev = lastResultByPathRef.current.get(file.path);
      if (prev !== undefined && prev !== file.result) {
        stalePaths.push(file.path);
      }
      lastResultByPathRef.current.set(file.path, file.result);
    }
    if (stalePaths.length === 0) return;
    for (const p of stalePaths) {
      attemptedPathsRef.current.delete(p);
    }
    setFileContents((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const p of stalePaths) {
        if (p in next) {
          delete next[p];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [modifiedFiles]);

  const filteredJumpFiles = useMemo(() => {
    const q = jumpQuery.trim().toLowerCase();
    if (!q) return modifiedFiles;
    return modifiedFiles.filter(
      (f) => f.name.toLowerCase().includes(q) || f.path.toLowerCase().includes(q),
    );
  }, [modifiedFiles, jumpQuery]);

  const allExpanded =
    modifiedFiles.length > 0 && modifiedFiles.every((f) => expandedFiles.has(f.path));

  const expandAllFiles = () => {
    const paths = modifiedFiles.map((f) => f.path);
    setExpandedFiles(new Set(paths));
    for (const path of paths) {
      if (fileContentsRef.current[path] === undefined) {
        void fetchFileContent(path);
      }
    }
  };

  const collapseAllFiles = () => {
    setExpandedFiles(new Set());
  };

  const handleJumpSelect = (path: string) => {
    setJumpOpen(false);
    setJumpQuery('');
    expandFileAndScroll(path);
  };

  const getPathHint = (path: string) => {
    if (!activeProjectPath) return '';
    const normalizedPath = path.replace(/\\/g, '/');
    const normalizedRoot = activeProjectPath.replace(/\\/g, '/');

    if (normalizedPath.startsWith(normalizedRoot)) {
      const rel = normalizedPath.slice(normalizedRoot.length).replace(/^\//, '');
      const parts = rel.split('/');
      parts.pop();
      return parts.join('/');
    }

    const parts = normalizedPath.split('/');
    parts.pop();
    const parent = parts.pop();
    return parent ? `.../${parent}` : '';
  };

  return (
    <div className="review-tab-container">
      <div className="review-header">
        <span className="review-title">{t('chat.review.title')}</span>
        <div className="review-actions" ref={jumpWrapRef}>
          <button
            type="button"
            className={`icon-btn ${jumpOpen ? 'active' : ''}`}
            title={t('chat.review.jumpToFile')}
            aria-label={t('chat.review.jumpToFile')}
            aria-expanded={jumpOpen}
            disabled={modifiedFiles.length === 0}
            onClick={() => {
              setJumpOpen((open) => {
                if (open) setJumpQuery('');
                return !open;
              });
            }}
          >
            <FileSearchIcon size={14} />
          </button>
          <button
            type="button"
            className="icon-btn"
            title={allExpanded ? t('chat.review.collapseAll') : t('chat.review.expandAll')}
            aria-label={allExpanded ? t('chat.review.collapseAll') : t('chat.review.expandAll')}
            disabled={modifiedFiles.length === 0}
            onClick={() => (allExpanded ? collapseAllFiles() : expandAllFiles())}
          >
            {allExpanded ? <FoldVerticalIcon size={14} /> : <UnfoldVerticalIcon size={14} />}
          </button>

          {jumpOpen && (
            <div className="review-jump-popover" role="listbox">
              <div className="review-jump-search">
                <SearchIcon size={14} />
                <input
                  ref={jumpInputRef}
                  className="review-jump-search-input"
                  value={jumpQuery}
                  onChange={(e) => setJumpQuery(e.target.value)}
                  placeholder={t('chat.review.jumpToFile')}
                  aria-label={t('chat.review.jumpToFile')}
                />
              </div>
              <div className="review-jump-list">
                {filteredJumpFiles.length === 0 ? (
                  <div className="review-jump-empty">{t('chat.review.noMatchingFiles')}</div>
                ) : (
                  filteredJumpFiles.map((file) => {
                    const pathHint = getPathHint(file.path);
                    return (
                      <button
                        key={file.path}
                        type="button"
                        className="review-jump-item"
                        role="option"
                        onClick={() => handleJumpSelect(file.path)}
                      >
                        <span className="review-jump-item-name">{file.name}</span>
                        {pathHint && <span className="review-jump-item-path">{pathHint}</span>}
                      </button>
                    );
                  })
                )}
              </div>
            </div>
          )}
        </div>
      </div>

      <div className="review-body" style={{ flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column' }}>
        {isIsolatedSession && (
          <div className="isolated-review-banner">
            <div className="isolated-review-banner-top">
              <span className="isolated-review-label">
                {activeSession?.isolation_kind === 'git_worktree' ? (
                  <GitBranchIcon size={13} />
                ) : (
                  <LayersIcon size={13} />
                )}
                <strong>
                  {activeSession?.isolation_kind === 'git_worktree'
                    ? `Worktree · ${activeSession.worktree_branch || 'isolated'}`
                    : 'Isolated Snapshot (CoW)'}
                </strong>
                <span className="isolated-review-count">
                  {isolatedChanges.length} {isolatedChanges.length === 1 ? 'change' : 'changes'}
                </span>
              </span>
              <span className="isolated-review-actions">
                <button
                  type="button"
                  className="icon-btn"
                  onClick={() => void refreshIsolatedChanges()}
                  disabled={loadingIsolated}
                  title="Refresh isolated workspace changes"
                >
                  <RefreshCwIcon size={12} className={loadingIsolated ? 'animate-spin' : undefined} />
                </button>
                <button
                  type="button"
                  className="isolated-apply-btn"
                  onClick={() => void handleApplyBack()}
                  disabled={applyingBack || isolatedChanges.length === 0}
                >
                  {applyingBack ? 'Applying…' : 'Apply Back'}
                </button>
              </span>
            </div>
            {isolatedChanges.length > 0 && (
              <div className="isolated-change-list">
                {isolatedChanges.map((item) => (
                  <div key={item.relative_path} className="isolated-change-row" title={item.relative_path}>
                    <span className={`isolated-status-tag status-${item.status}`}>
                      {item.status === 'added' ? 'A' : item.status === 'deleted' ? 'D' : 'M'}
                    </span>
                    <span className="isolated-change-path">{item.relative_path}</span>
                  </div>
                ))}
              </div>
            )}
            {applyStatus && <div className="isolated-apply-status">{applyStatus}</div>}
            {applyError && <div className="isolated-apply-error">{applyError}</div>}
          </div>
        )}
        {modifiedFiles.length === 0 ? (
          <div className="empty-message">{t('chat.review.noChanges')}</div>
        ) : (
          <div className="review-files-list" style={{ display: 'flex', flexDirection: 'column' }}>
            {modifiedFiles.map((file) => {
              const isExpanded = expandedFiles.has(file.path);
              const pathHint = getPathHint(file.path);

              return (
                <div
                  key={file.path}
                  id={`review-file-${file.path}`}
                  className="review-file-item"
                  style={{ borderBottom: '1px solid var(--border-color)' }}
                >
                  <div
                    className={`review-file-header ${isExpanded ? 'active' : ''}`}
                    onClick={() => toggleFileExpanded(file.path)}
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      padding: '12px 16px',
                      cursor: 'pointer',
                      userSelect: 'none',
                      transition: 'background-color 0.15s',
                      backgroundColor: isExpanded ? 'var(--bg-1, #ffffff)' : 'transparent',
                    }}
                    onMouseEnter={(e) => {
                      if (!isExpanded) {
                        e.currentTarget.style.backgroundColor =
                          'var(--overlay-0_04, rgba(0,0,0,0.02))';
                      }
                    }}
                    onMouseLeave={(e) => {
                      if (!isExpanded) e.currentTarget.style.backgroundColor = 'transparent';
                    }}
                  >
                    <span className="file-icon-wrapper" style={{ marginRight: '8px', display: 'flex', alignItems: 'center' }}>
                      {getFileIcon(file.name)}
                    </span>
                    <span className="file-name" style={{ fontSize: '13px', fontWeight: 500, color: 'var(--text-main)' }}>
                      {file.name}
                    </span>
                    {pathHint && (
                      <span
                        className="path-hint"
                        style={{
                          fontSize: '11px',
                          color: 'var(--text-muted)',
                          marginLeft: '6px',
                          flex: 1,
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                      >
                        {pathHint}
                      </span>
                    )}
                    {!pathHint && <div style={{ flex: 1 }} />}

                    <div style={{ display: 'flex', alignItems: 'center', gap: '8px', marginRight: '12px', fontSize: '12px', fontWeight: 600 }}>
                      {file.additions > 0 && <span style={{ color: 'var(--success)' }}>+{file.additions}</span>}
                      {file.deletions > 0 && <span style={{ color: 'var(--danger)' }}>-{file.deletions}</span>}
                      {file.additions === 0 && file.deletions === 0 && (
                        <span style={{ color: 'var(--text-muted)' }}>0</span>
                      )}
                    </div>

                    <span style={{ color: 'var(--text-muted)', display: 'flex', alignItems: 'center' }}>
                      {isExpanded ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
                    </span>
                  </div>

                  {isExpanded && (
                    <FileDiffViewer
                      filePath={file.path}
                      diffRows={file.diffRows}
                      fileContent={fileContents[file.path]}
                      onFetchContent={fetchFileContent}
                    />
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
});
