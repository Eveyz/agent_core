import { memo, useState, useMemo, useEffect, useCallback } from 'react';
import { useSelector } from 'react-redux';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import PanelRightCloseIcon from 'lucide-react/dist/esm/icons/panel-right-close.mjs';
import FilePlusIcon from 'lucide-react/dist/esm/icons/file-plus.mjs';
import ListIcon from 'lucide-react/dist/esm/icons/list.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import BookOpenIcon from 'lucide-react/dist/esm/icons/book-open.mjs';
import MonitorIcon from 'lucide-react/dist/esm/icons/monitor.mjs';
import { ReviewTab } from '../review/ReviewTab';
import { OverviewTab } from '../review/OverviewTab';
import { DocumentTab } from '../review/DocumentTab';
import { PreviewPanel } from '../preview/PreviewPanel';
import { RootState } from '../../store';
import { selectActiveSessionEntries } from '../../features/chat/selectors';
import { selectHasPreviewSession, selectPreviewPanelOpen, showPreviewPanel } from '../../features/preview/previewSlice';

export type RightSidebarTab = 'overview' | 'review' | 'plan' | 'walkthrough' | 'preview';

export interface RightSidebarOpenRequest {
  tab?: RightSidebarTab;
  filePath?: string;
  section?: string;
  seq: number;
}

interface RightSidebarProps {
  sidebarRef: React.RefObject<HTMLDivElement | null>;
  isExpanded: boolean;
  onToggle: () => void;
  openRequest?: RightSidebarOpenRequest | null;
}

const EXPANDED_STYLE: React.CSSProperties = { width: 500 };

const RightSidebarExpanded = memo(function RightSidebarExpanded({
  activeTab,
  setActiveTab,
  onToggle,
}: {
  activeTab: RightSidebarTab;
  setActiveTab: (tab: RightSidebarTab) => void;
  onToggle: () => void;
}) {
  const dispatch = useAppDispatch();
  const hasPreviewSession = useSelector(selectHasPreviewSession);
  const activePreviewId = useSelector((state: RootState) => state.preview.activePreviewId);
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.path : undefined;
  });
  const entries = useSelector(selectActiveSessionEntries);

  // Extract a stable sorted key of written artifact paths so token streaming
  // does not recreate `planPaths`/`walkthroughPaths` and spam `read_file` IPC.
  const artifactsKey = useMemo(() => {
    const files = new Set<string>();
    for (const entry of entries) {
      if (entry.type !== 'turn' || !entry.blocks) continue;
      for (const block of entry.blocks) {
        if (
          block.type === 'tool' &&
          !block.is_error &&
          block.result &&
          (block.name === 'write_to_file' || block.name === 'write_file')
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

  const artifactPaths = useMemo(
    () => (artifactsKey ? artifactsKey.split('\0') : []),
    [artifactsKey],
  );

  const hasPlan = useMemo(
    () =>
      artifactPaths.some((path) => {
        const lower = path.toLowerCase();
        return lower.includes('plan.md') || lower.includes('implementation_plan.md');
      }),
    [artifactPaths],
  );

  const hasWalkthrough = useMemo(
    () => artifactPaths.some((path) => path.toLowerCase().includes('walkthrough.md')),
    [artifactPaths],
  );

  const planPaths = useMemo(() => {
    const fromSession = artifactPaths.filter((path) => {
      const lower = path.toLowerCase();
      return lower.endsWith('plan.md') || lower.endsWith('implementation_plan.md');
    });
    return [...fromSession, 'docs/active_plans/PLAN.md', 'PLAN.md'];
  }, [artifactPaths]);

  const walkthroughPaths = useMemo(() => {
    const fromSession = artifactPaths.filter((path) =>
      path.toLowerCase().endsWith('walkthrough.md'),
    );
    return [
      ...fromSession,
      'docs/active_plans/walkthrough.md',
      'docs/walkthrough.md',
      'walkthrough.md',
      'docs/archive/walkthrough.md',
    ];
  }, [artifactPaths]);

  const reopenPreview = useCallback(() => {
    if (!activePreviewId) return;
    void dispatch(showPreviewPanel(activePreviewId));
  }, [activePreviewId, dispatch]);

  useEffect(() => {
    if (activeTab === 'plan' && !hasPlan) {
      setActiveTab('overview');
    } else if (activeTab === 'walkthrough' && !hasWalkthrough) {
      setActiveTab('overview');
    } else if (activeTab === 'preview' && !hasPreviewSession) {
      setActiveTab('overview');
    }
  }, [activeTab, hasPlan, hasWalkthrough, hasPreviewSession, setActiveTab]);

  return (
    <>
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
              Implementation Plan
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
        </div>
        <button className="right-sidebar-toggle" onClick={onToggle} title="收起右侧栏">
          <PanelRightCloseIcon size={16} />
        </button>
      </div>
      <div className="right-sidebar-content">
        {activeTab === 'overview' && <OverviewTab />}
        {activeTab === 'review' && <ReviewTab />}
        {activeTab === 'preview' && hasPreviewSession && <PreviewPanel />}
        {activeTab === 'plan' && (
          <DocumentTab
            projectPath={activeProjectPath}
            relativePaths={planPaths}
            title="Implementation Plan"
            placeholderMessage="Create a PLAN.md file inside your project's docs/active_plans/ directory to display your implementation plan here."
          />
        )}
        {activeTab === 'walkthrough' && (
          <DocumentTab
            projectPath={activeProjectPath}
            relativePaths={walkthroughPaths}
            title="Walkthrough"
            placeholderMessage="Create a walkthrough.md file inside your project's docs/active_plans/ or docs/ directory to display your completion walkthrough here."
          />
        )}
      </div>
    </>
  );
});

export const RightSidebar = memo(function RightSidebar({
  sidebarRef,
  isExpanded,
  onToggle,
  openRequest,
}: RightSidebarProps) {
  const [activeTab, setActiveTab] = useState<RightSidebarTab>(
    () => openRequest?.tab ?? 'overview',
  );
  const previewPanelOpen = useSelector(selectPreviewPanelOpen);

  useEffect(() => {
    if (previewPanelOpen) {
      setActiveTab('preview');
    }
  }, [previewPanelOpen]);

  useEffect(() => {
    if (!openRequest) return;
    if (openRequest.tab) {
      setActiveTab(openRequest.tab);
    }
    if (openRequest.filePath || openRequest.section) {
      // Replay deep-link details on next animation frame so lazy-mounted
      // ReviewTab / OverviewTab listeners receive the initial request.
      const raf = requestAnimationFrame(() => {
        window.dispatchEvent(
          new CustomEvent('open-right-sidebar', {
            detail: { ...openRequest, __replayed: true },
          }),
        );
      });
      return () => cancelAnimationFrame(raf);
    }
  }, [openRequest]);

  useEffect(() => {
    const handleOpen = (e: Event) => {
      const customEvent = e as CustomEvent<{ tab?: RightSidebarTab; __replayed?: boolean }>;
      if (customEvent.detail?.__replayed) return;
      if (customEvent.detail?.tab) {
        setActiveTab(customEvent.detail.tab);
      }
    };
    window.addEventListener('open-right-sidebar', handleOpen);
    return () => window.removeEventListener('open-right-sidebar', handleOpen);
  }, []);

  return (
    <aside
      className={`right-sidebar ${!isExpanded ? 'right-sidebar-collapsed' : ''}`}
      ref={sidebarRef}
      style={isExpanded ? EXPANDED_STYLE : undefined}
    >
      {isExpanded && (
        <RightSidebarExpanded
          activeTab={activeTab}
          setActiveTab={setActiveTab}
          onToggle={onToggle}
        />
      )}
    </aside>
  );
});
