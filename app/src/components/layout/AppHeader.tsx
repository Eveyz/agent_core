import { memo } from 'react';
import PanelRightOpenIcon from 'lucide-react/dist/esm/icons/panel-right-open.mjs';
import PanelLeftOpenIcon from 'lucide-react/dist/esm/icons/panel-left-open.mjs';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import MonitorIcon from 'lucide-react/dist/esm/icons/monitor.mjs';
import { SessionTitle } from './SessionTitle';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useSelector } from 'react-redux';
import { createSession } from '../../features/project/projectSlice';
import { selectDormantPreview, showPreviewPanel } from '../../features/preview/previewSlice';

interface AppHeaderProps {
  sessionTitle: string;
  viewingSubagentPath: Array<{ id: string; name: string }>;
  activeSessionId: string | null;
  activeProjectId: string | null;
  sidebarCollapsed: boolean;
  onExpandSidebar: () => void;
  rightSidebarExpanded?: boolean;
  onToggleRightSidebar?: () => void;
  hideTitle?: boolean;
}

export const AppHeader = memo(function AppHeader({
  sessionTitle,
  viewingSubagentPath,
  activeSessionId,
  activeProjectId,
  sidebarCollapsed,
  onExpandSidebar,
  rightSidebarExpanded,
  onToggleRightSidebar,
  hideTitle,
}: AppHeaderProps) {
  const dispatch = useAppDispatch();
  const dormantPreview = useSelector(selectDormantPreview);

  const reopenPreview = () => {
    if (!dormantPreview) return;
    void dispatch(showPreviewPanel(dormantPreview.id));
    window.dispatchEvent(
      new CustomEvent('open-right-sidebar', { detail: { tab: 'preview' } }),
    );
    if (!rightSidebarExpanded && onToggleRightSidebar) {
      onToggleRightSidebar();
    }
  };

  return (
    <header className={`main-header ${hideTitle ? 'floating' : ''}`}>
      <div style={{ display: 'flex', alignItems: 'center', gap: '8px' }}>
        {sidebarCollapsed && (
          <>
            <div style={{ width: 60, flexShrink: 0 }} />
            <button className="sidebar-expand-btn" onClick={onExpandSidebar} title="展开侧边栏">
              <PanelLeftOpenIcon size={16} />
            </button>
            <button
              className="sidebar-expand-btn"
              onClick={() => {
                if (activeProjectId) {
                  dispatch(createSession(activeProjectId));
                }
              }}
              title="新建会话"
            >
              <PlusIcon size={16} />
            </button>
          </>
        )}
        {!hideTitle && (
          <SessionTitle
            sessionTitle={sessionTitle}
            viewingSubagentPath={viewingSubagentPath}
            activeSessionId={activeSessionId}
            activeProjectId={activeProjectId}
          />
        )}
      </div>
      <div className="header-actions">
        {dormantPreview && (
          <button className="icon-btn" onClick={reopenPreview} title="重新打开预览">
            <MonitorIcon size={16} />
          </button>
        )}
        {onToggleRightSidebar && !rightSidebarExpanded && (
          <button className="icon-btn" onClick={onToggleRightSidebar} title="展开右侧栏">
            <PanelRightOpenIcon size={16} />
          </button>
        )}
      </div>
    </header>
  );
});
