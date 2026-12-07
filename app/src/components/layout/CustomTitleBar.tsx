import { memo } from "react";
import PanelLeftIcon from "lucide-react/dist/esm/icons/panel-left.mjs";
import PanelRightIcon from "lucide-react/dist/esm/icons/panel-right.mjs";

const TITLE_BAR_HEIGHT = 44;

const DRAG_STYLE: React.CSSProperties = {
  height: TITLE_BAR_HEIGHT,
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  padding: "0 8px 0 8px",
  backgroundColor: "var(--bg-sidebar)",
  borderRight: "1px solid var(--border-color)",
  userSelect: "none",
  flexShrink: 0,
  WebkitAppRegion: "drag",
  appRegion: "drag",
};

const NO_DRAG_STYLE: React.CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "center",
  width: 28,
  height: 28,
  borderRadius: 6,
  cursor: "pointer",
  color: "var(--text-primary)",
  marginRight: 4,
  WebkitAppRegion: "no-drag",
  appRegion: "no-drag",
};

const TRAFFIC_LIGHT_SPACER_STYLE: React.CSSProperties = { width: 72, flexShrink: 0 };
const FLEX_SPACER_STYLE: React.CSSProperties = { flex: 1 };

export const CustomTitleBar = memo(function CustomTitleBar({
  sidebarCollapsed,
  onToggleSidebar,
}: {
  sidebarCollapsed: boolean;
  onToggleSidebar: () => void;
}) {
  return (
    <div style={DRAG_STYLE}>
      {/* Left: window controls spacer for native traffic lights */}
      <div style={TRAFFIC_LIGHT_SPACER_STYLE} />

      {/* Center: flex spacer (draggable) */}
      <div style={FLEX_SPACER_STYLE} />

      {/* Right: sidebar toggle */}
      <span
        onClick={onToggleSidebar}
        title={sidebarCollapsed ? "展开侧边栏" : "收起侧边栏"}
        style={NO_DRAG_STYLE}
        onMouseEnter={(e) =>
          (e.currentTarget.style.background = "var(--overlay-0_1)")
        }
        onMouseLeave={(e) =>
          (e.currentTarget.style.background = "transparent")
        }
      >
        {sidebarCollapsed ? (
          <PanelRightIcon size={16} />
        ) : (
          <PanelLeftIcon size={16} />
        )}
      </span>
    </div>
  );
});
