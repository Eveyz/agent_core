import { memo, useState, useMemo, useEffect, useCallback, useRef } from 'react';
import './RightSidebar.css';
import { useSelector, useStore } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import PanelRightCloseIcon from 'lucide-react/dist/esm/icons/panel-right-close.mjs';
import FilePlusIcon from 'lucide-react/dist/esm/icons/file-plus.mjs';
import ListIcon from 'lucide-react/dist/esm/icons/list.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import BookOpenIcon from 'lucide-react/dist/esm/icons/book-open.mjs';
import MonitorIcon from 'lucide-react/dist/esm/icons/monitor.mjs';
import FileIcon from 'lucide-react/dist/esm/icons/file.mjs';
import { ReviewTab } from '../review/ReviewTab';
import { OverviewTab } from '../review/OverviewTab';
import { DocumentTab } from '../review/DocumentTab';
import { PreviewPanel } from '../preview/PreviewPanel';
import { RootState } from '../../store';
import { selectStructureRevision } from '../../features/chat/selectors';
import type { ChatEntry } from '../../features/chat/types';

const EMPTY_ENTRIES: ChatEntry[] = [];
const EMPTY_PATHS: string[] = [];
import {
  selectActiveSessionMeta,
  type SessionArtifact,
} from '../../features/project/projectSlice';
import {
  selectHasPreviewSession,
  selectPreviewPanelOpen,
  showPreviewPanel,
} from '../../features/preview/previewSlice';
import {
  clearRightSidebarOpenRequest,
  type RightSidebarTab,
} from '../../features/ui/uiSlice';

export type { RightSidebarTab, RightSidebarOpenRequest } from '../../features/ui/uiSlice';

interface RightSidebarProps {
  sidebarRef: React.RefObject<HTMLDivElement | null>;
  onToggle: () => void;
}

const EXPANDED_STYLE: React.CSSProperties = { width: 500 };

export const RightSidebar = memo(function RightSidebar({
  sidebarRef,
  onToggle,
}: RightSidebarProps) {
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const openRequest = useSelector((state: RootState) => state.ui.rightSidebarOpenRequest);
  const previewPanelOpen = useSelector(selectPreviewPanelOpen);
  const hasPreviewSession = useSelector(selectHasPreviewSession);
  const activePreviewId = useSelector((state: RootState) => state.preview.activePreviewId);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const activeSessionCwd = useSelector((state: RootState) => selectActiveSessionMeta(state)?.cwd);
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.path : undefined;
  });
  const effectiveWorkspacePath = activeSessionCwd || activeProjectPath;
  const [activeTab, setActiveTab] = useState<RightSidebarTab>(
    () => openRequest?.tab ?? (previewPanelOpen ? 'preview' : 'overview'),
  );
  const [selectedArtifact, setSelectedArtifact] = useState<{
    path: string;
    name: string;
  } | null>(() =>
    openRequest?.artifactPath
      ? {
          path: openRequest.artifactPath,
          name:
            openRequest.artifactName ||
            openRequest.artifactPath.split(/[\\/]/).pop() ||
            'Artifact',
        }
      : null,
  );
  const [overviewFocusRequest, setOverviewFocusRequest] = useState<{
    section: string;
    seq: number;
  } | null>(() =>
    openRequest?.tab === 'overview' && openRequest.section
      ? { section: openRequest.section, seq: openRequest.seq }
      : null,
  );
  const [reviewFocusRequest, setReviewFocusRequest] = useState<{
    filePath: string;
    seq: number;
  } | null>(() =>
    openRequest?.filePath
      ? { filePath: openRequest.filePath, seq: openRequest.seq }
      : null,
  );
  // Subscribe only to structural revisions (tools/turns/lifecycle), never 60fps text streaming.
  const structureRevision = useSelector(selectStructureRevision);
  const entries = useMemo(
    () => (activeSessionId ? store.getState().chat.entries[activeSessionId] ?? EMPTY_ENTRIES : EMPTY_ENTRIES),
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [store, activeSessionId, structureRevision],
  );
  const [sessionArtifacts, setSessionArtifacts] = useState<SessionArtifact[]>([]);
  const [artifactsLoadedSessionId, setArtifactsLoadedSessionId] = useState<string | null>(null);
  const artifactsLoaded = !activeSessionId || artifactsLoadedSessionId === activeSessionId;

  // Clear per-session artifact & focus state only when switching to a different session.
  const prevSessionIdRef = useRef(activeSessionId);
  useEffect(() => {
    if (prevSessionIdRef.current === activeSessionId) return;
    prevSessionIdRef.current = activeSessionId;
    setSelectedArtifact(null);
    setOverviewFocusRequest(null);
    setReviewFocusRequest(null);
  }, [activeSessionId]);

  useEffect(() => {
    if (previewPanelOpen) {
      setActiveTab('preview');
    }
  }, [previewPanelOpen]);

  useEffect(() => {
    if (!openRequest) return;
    if (openRequest.artifactPath) {
      setSelectedArtifact({
        path: openRequest.artifactPath,
        name:
          openRequest.artifactName ||
          openRequest.artifactPath.split(/[\\/]/).pop() ||
          'Artifact',
      });
    }
    if (openRequest.tab) {
      setActiveTab(openRequest.tab);
    }
    if (openRequest.tab === 'overview' && openRequest.section) {
      setOverviewFocusRequest({ section: openRequest.section, seq: openRequest.seq });
    }
    if (openRequest.filePath) {
      setReviewFocusRequest({ filePath: openRequest.filePath, seq: openRequest.seq });
    }
    dispatch(clearRightSidebarOpenRequest());
  }, [openRequest, dispatch]);

  // Extract a stable sorted key of written artifact paths so token streaming
  // does not recreate `planPaths`/`walkthroughPaths` and spam IPC.
  const artifactsKey = useMemo(() => {
    const files = new Set<string>();
    for (const entry of entries) {
      if (entry.type !== 'turn' || !entry.blocks) continue;
      for (const block of entry.blocks) {
        if (
          block.type === 'tool' &&
          !block.is_error &&
          block.result &&
          (block.name === 'write_to_file' ||
            block.name === 'write_file' ||
            block.name === 'edit' ||
            block.name === 'edit_file')
        ) {
          const args = block.args as Record<string, unknown> | undefined;
          const path =
            (args?.TargetFile as string | undefined) ||
            (args?.file_path as string | undefined) ||
            (args?.path as string | undefined);
          if (path) {
            files.add(path);
          }
        }
      }
    }
    return files.size > 0 ? Array.from(files).sort().join('\0') : '';
  }, [entries]);

  // Keep backend-indexed + disk-discovered session artifacts fresh across turns.
  useEffect(() => {
    if (!activeSessionId) {
      setSessionArtifacts([]);
      setArtifactsLoadedSessionId(null);
      return;
    }
    let cancelled = false;
    void invoke<SessionArtifact[]>('list_session_artifacts', { sessionId: activeSessionId })
      .then((list) => {
        if (!cancelled) {
          setSessionArtifacts(Array.isArray(list) ? list : []);
          setArtifactsLoadedSessionId(activeSessionId);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setSessionArtifacts([]);
          setArtifactsLoadedSessionId(activeSessionId);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [activeSessionId, artifactsKey, entries.length]);

  const artifactPaths = useMemo(
    () => (artifactsKey ? artifactsKey.split('\0') : []),
    [artifactsKey],
  );

  const backendPlanPaths = useMemo(
    () =>
      sessionArtifacts
        .filter((a) => a.kind === 'plan')
        .map((a) => a.path),
    [sessionArtifacts],
  );

  const backendWalkthroughPaths = useMemo(
    () =>
      sessionArtifacts
        .filter((a) => a.kind === 'walkthrough')
        .map((a) => a.path),
    [sessionArtifacts],
  );

  const hasPlan = useMemo(
    () =>
      backendPlanPaths.length > 0 ||
      artifactPaths.some((path) => {
        const lower = path.toLowerCase();
        return lower.includes('plan.md') || lower.includes('implementation_plan.md');
      }),
    [backendPlanPaths, artifactPaths],
  );

  const hasWalkthrough = useMemo(
    () =>
      backendWalkthroughPaths.length > 0 ||
      artifactPaths.some((path) => path.toLowerCase().includes('walkthrough.md')),
    [backendWalkthroughPaths, artifactPaths],
  );

  const planPaths = useMemo(() => {
    const fromSession = artifactPaths.filter((path) => {
      const lower = path.toLowerCase();
      return lower.endsWith('plan.md') || lower.endsWith('implementation_plan.md');
    });
    return Array.from(
      new Set([
        ...backendPlanPaths,
        ...fromSession,
        'plan.md',
        'implementation_plan.md',
        'docs/active_plans/PLAN.md',
        'PLAN.md',
      ]),
    );
  }, [backendPlanPaths, artifactPaths]);

  const walkthroughPaths = useMemo(() => {
    const fromSession = artifactPaths.filter((path) =>
      path.toLowerCase().endsWith('walkthrough.md'),
    );
    return Array.from(
      new Set([
        ...backendWalkthroughPaths,
        ...fromSession,
        'walkthrough.md',
        'docs/active_plans/walkthrough.md',
        'docs/walkthrough.md',
        'docs/archive/walkthrough.md',
      ]),
    );
  }, [backendWalkthroughPaths, artifactPaths]);

  const reopenPreview = useCallback(() => {
    if (!activePreviewId) return;
    void dispatch(showPreviewPanel(activePreviewId));
  }, [activePreviewId, dispatch]);

  useEffect(() => {
    if (activeTab === 'plan' && artifactsLoaded && !hasPlan) {
      setActiveTab('overview');
    } else if (activeTab === 'walkthrough' && artifactsLoaded && !hasWalkthrough) {
      setActiveTab('overview');
    } else if (activeTab === 'artifact' && !selectedArtifact) {
      setActiveTab('overview');
    } else if (activeTab === 'preview' && !hasPreviewSession) {
      setActiveTab('overview');
    }
  }, [
    activeTab,
    artifactsLoaded,
    hasPlan,
    hasWalkthrough,
    hasPreviewSession,
    selectedArtifact,
  ]);

  const selectedArtifactPaths = useMemo(
    () => (selectedArtifact ? [selectedArtifact.path] : EMPTY_PATHS),
    [selectedArtifact],
  );

  return (
    <aside className="right-sidebar" ref={sidebarRef} style={EXPANDED_STYLE}>
      <div className="right-sidebar-header">
        <div className="right-sidebar-tabs">
          <button
            className={`tab-btn ${activeTab === 'overview' ? 'active' : ''}`}
            onClick={() => setActiveTab('overview')}
          >
            <ListIcon size={14} className="tab-icon" />
            Overview
          </button>
          <button
            className={`tab-btn ${activeTab === 'review' ? 'active' : ''}`}
            onClick={() => setActiveTab('review')}
          >
            <FilePlusIcon size={14} className="tab-icon" />
            Review
          </button>
          {hasPreviewSession && (
            <button
              className={`tab-btn ${activeTab === 'preview' ? 'active' : ''}`}
              onClick={() => {
                setActiveTab('preview');
                reopenPreview();
              }}
            >
              <MonitorIcon size={14} className="tab-icon" />
              Preview
            </button>
          )}
          {hasPlan && (
            <button
              className={`tab-btn ${activeTab === 'plan' ? 'active' : ''}`}
              onClick={() => setActiveTab('plan')}
            >
              <FileTextIcon size={14} className="tab-icon" />
              Plan
            </button>
          )}
          {hasWalkthrough && (
            <button
              className={`tab-btn ${activeTab === 'walkthrough' ? 'active' : ''}`}
              onClick={() => setActiveTab('walkthrough')}
            >
              <BookOpenIcon size={14} className="tab-icon" />
              Walkthrough
            </button>
          )}
          {selectedArtifact && (
            <button
              className={`tab-btn ${activeTab === 'artifact' ? 'active' : ''}`}
              onClick={() => setActiveTab('artifact')}
              title={selectedArtifact.path}
            >
              <FileIcon size={14} className="tab-icon" />
              {selectedArtifact.name}
            </button>
          )}
        </div>
        <button className="right-sidebar-toggle" onClick={onToggle} title="收起右侧栏">
          <PanelRightCloseIcon size={16} />
        </button>
      </div>
      <div className="right-sidebar-content">
        {activeTab === 'overview' && (
          <OverviewTab
            focusSectionRequest={overviewFocusRequest}
            sessionArtifacts={sessionArtifacts}
          />
        )}
        {activeTab === 'review' && <ReviewTab focusFileRequest={reviewFocusRequest} />}
        {activeTab === 'preview' && hasPreviewSession && <PreviewPanel />}
        {activeTab === 'plan' && (
          <DocumentTab
            sessionId={activeSessionId}
            projectPath={effectiveWorkspacePath}
            relativePaths={planPaths}
            title="Implementation Plan"
            placeholderMessage="Switch to Plan mode or ask the agent to write plan.md to display your implementation plan here."
          />
        )}
        {activeTab === 'walkthrough' && (
          <DocumentTab
            sessionId={activeSessionId}
            projectPath={effectiveWorkspacePath}
            relativePaths={walkthroughPaths}
            title="Walkthrough"
            placeholderMessage="Ask the agent to write walkthrough.md to display a completion walkthrough here."
          />
        )}
        {activeTab === 'artifact' && selectedArtifact && (
          <DocumentTab
            sessionId={activeSessionId}
            projectPath={effectiveWorkspacePath}
            relativePaths={selectedArtifactPaths}
            title={selectedArtifact.name}
            placeholderMessage="This artifact file could not be read from disk."
          />
        )}
      </div>
    </aside>
  );
});
