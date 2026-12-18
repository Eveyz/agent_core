import {
  Fragment,
  useLayoutEffect,
  useRef,
  type KeyboardEvent as ReactKeyboardEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";

export interface ContextMenuAnchor {
  /** Trigger element bounding rect when opened from a button. */
  rect?: {
    left: number;
    right: number;
    top: number;
    bottom: number;
    width: number;
    height: number;
  };
  /** Viewport click coordinates fallback (used when rect is absent or 0x0). */
  x: number;
  y: number;
  /** Trigger element reference for focus return on Escape and toggle coordination. */
  triggerEl?: HTMLElement | null;
  /** True when opened via keyboard activation (e.g. Enter/Space). */
  openedByKeyboard?: boolean;
}

export interface SidebarContextMenuItem {
  id: string;
  label: string;
  icon?: ReactNode;
  danger?: boolean;
  separatorBefore?: boolean;
  onSelect: () => void;
}

interface SidebarContextMenuProps {
  anchor: ContextMenuAnchor;
  items: SidebarContextMenuItem[];
  ariaLabel: string;
  onClose: () => void;
}

const VIEWPORT_MARGIN = 8;
const TRIGGER_GAP = 4;
const MENU_ITEM_SELECTOR = '[role="menuitem"]:not([disabled])';

/**
 * Feature-detect native Popover API directly on `HTMLElement.prototype`.
 */
export function supportsNativePopover(): boolean {
  return (
    typeof HTMLElement !== "undefined" &&
    Object.prototype.hasOwnProperty.call(HTMLElement.prototype, "popover") &&
    typeof HTMLElement.prototype.showPopover === "function"
  );
}

/**
 * Computes viewport-clamped menu coordinates with block/inline edge-flipping
 * so the menu stays on screen near viewport boundaries while escaping sidebar
 * overflow/containment clipping.
 */
export function computeMenuPosition(
  anchor: ContextMenuAnchor,
  menuWidth: number,
  menuHeight: number,
  viewportWidth: number,
  viewportHeight: number,
): { left: number; top: number } {
  const hasRect =
    anchor.rect !== undefined &&
    (anchor.rect.width > 0 || anchor.rect.height > 0);

  const rawLeft = hasRect ? anchor.rect!.left : anchor.x;
  const rawTop = hasRect ? anchor.rect!.bottom + TRIGGER_GAP : anchor.y;

  let left = rawLeft;
  if (left + menuWidth > viewportWidth - VIEWPORT_MARGIN) {
    left = hasRect ? anchor.rect!.right - menuWidth : anchor.x - menuWidth;
  }
  left = Math.max(
    VIEWPORT_MARGIN,
    Math.min(
      left,
      Math.max(VIEWPORT_MARGIN, viewportWidth - menuWidth - VIEWPORT_MARGIN),
    ),
  );

  let top = rawTop;
  if (top + menuHeight > viewportHeight - VIEWPORT_MARGIN) {
    const flippedTop = hasRect
      ? anchor.rect!.top - menuHeight - TRIGGER_GAP
      : anchor.y - menuHeight;
    if (flippedTop >= VIEWPORT_MARGIN) {
      top = flippedTop;
    }
  }
  top = Math.max(
    VIEWPORT_MARGIN,
    Math.min(
      top,
      Math.max(VIEWPORT_MARGIN, viewportHeight - menuHeight - VIEWPORT_MARGIN),
    ),
  );

  return { left, top };
}

/**
 * Top-layer dropdown menu rendered via React Portal into `document.body` and
 * promoted with the native Popover API (`popover="auto"`) when supported.
 * Escapes `.sidebar-scrollable { contain: layout style }` and `.sidebar { overflow: hidden }`
 * while providing full ARIA menu keyboard navigation and viewport edge flipping.
 */
export function SidebarContextMenu({
  anchor,
  items,
  ariaLabel,
  onClose,
}: SidebarContextMenuProps) {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const nativePopover = supportsNativePopover();

  useLayoutEffect(() => {
    const el = menuRef.current;
    if (!el) return;

    let closed = false;
    const hideNative = () => {
      if (!nativePopover || typeof el.hidePopover !== "function") return;
      try {
        if (el.matches(":popover-open")) {
          el.hidePopover();
        }
      } catch {
        // Ignore if already detached or closed.
      }
    };

    const safeClose = (restoreFocus = false) => {
      if (closed) return;
      closed = true;
      hideNative();
      onCloseRef.current();
      if (restoreFocus) {
        anchor.triggerEl?.focus({ preventScroll: true });
      }
    };

    if (nativePopover) {
      try {
        if (!el.matches(":popover-open")) {
          try {
            (el.showPopover as (opts?: { source?: HTMLElement }) => void)(
              anchor.triggerEl ? { source: anchor.triggerEl } : undefined,
            );
          } catch {
            el.showPopover();
          }
        }
      } catch {
        // Ignore if detached during concurrent render.
      }
    }

    const rect = el.getBoundingClientRect();
    const menuWidth = rect.width || el.offsetWidth || 160;
    const menuHeight = rect.height || el.offsetHeight || 40;
    const { left, top } = computeMenuPosition(
      anchor,
      menuWidth,
      menuHeight,
      window.innerWidth,
      window.innerHeight,
    );
    el.style.left = `${left}px`;
    el.style.top = `${top}px`;

    if (anchor.openedByKeyboard) {
      const firstItem = el.querySelector<HTMLElement>(MENU_ITEM_SELECTOR);
      (firstItem ?? el).focus({ preventScroll: true });
    } else {
      el.focus({ preventScroll: true });
    }

    const handleToggle = (event: Event) => {
      const toggleEvent = event as ToggleEvent;
      // Ignore stale queued `toggle` events from a prior cleanup (e.g. React.StrictMode
      // mount -> hidePopover -> remount showPopover) when the popover is currently open.
      if (toggleEvent.newState === "closed" && !el.matches(":popover-open")) {
        safeClose(false);
      }
    };

    const handleOutsideMouseDown = (event: MouseEvent) => {
      const target = event.target as Node | null;
      if (!target) return;
      if (el.contains(target)) return;
      if (anchor.triggerEl && anchor.triggerEl.contains(target)) return;
      safeClose(false);
    };

    const handleDocumentKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        safeClose(true);
      }
    };

    const handleScrollOrResize = (event: Event) => {
      if (
        event.type === "scroll" &&
        event.target instanceof Node &&
        el.contains(event.target)
      ) {
        return;
      }
      safeClose(false);
    };

    if (nativePopover) {
      el.addEventListener("toggle", handleToggle);
    } else {
      document.addEventListener("mousedown", handleOutsideMouseDown);
    }
    document.addEventListener("keydown", handleDocumentKeyDown);
    window.addEventListener("scroll", handleScrollOrResize, true);
    window.addEventListener("resize", handleScrollOrResize);

    return () => {
      closed = true;
      if (nativePopover) {
        el.removeEventListener("toggle", handleToggle);
        hideNative();
      } else {
        document.removeEventListener("mousedown", handleOutsideMouseDown);
      }
      document.removeEventListener("keydown", handleDocumentKeyDown);
      window.removeEventListener("scroll", handleScrollOrResize, true);
      window.removeEventListener("resize", handleScrollOrResize);
    };
  }, [anchor, nativePopover]);

  const handleKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      anchor.triggerEl?.focus({ preventScroll: true });
      return;
    }
    if (e.key === "Tab") {
      onClose();
      return;
    }

    const el = menuRef.current;
    if (!el) return;
    const menuItems = Array.from(el.querySelectorAll<HTMLElement>(MENU_ITEM_SELECTOR));
    if (menuItems.length === 0) return;

    const currentIdx = menuItems.indexOf(document.activeElement as HTMLElement);
    if (e.key === "ArrowDown") {
      e.preventDefault();
      const next = currentIdx < 0 ? 0 : (currentIdx + 1) % menuItems.length;
      menuItems[next]?.focus({ preventScroll: true });
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      const next = currentIdx <= 0 ? menuItems.length - 1 : currentIdx - 1;
      menuItems[next]?.focus({ preventScroll: true });
    } else if (e.key === "Home") {
      e.preventDefault();
      menuItems[0]?.focus({ preventScroll: true });
    } else if (e.key === "End") {
      e.preventDefault();
      menuItems[menuItems.length - 1]?.focus({ preventScroll: true });
    }
  };

  if (typeof document === "undefined") return null;

  const popoverAttrs = nativePopover ? { popover: "auto" as const } : {};

  return createPortal(
    <div
      ref={menuRef}
      className="context-menu"
      role="menu"
      aria-label={ariaLabel}
      tabIndex={-1}
      onClick={(e) => e.stopPropagation()}
      onKeyDown={handleKeyDown}
      {...popoverAttrs}
    >
      {items.map((item) => (
        <Fragment key={item.id}>
          {item.separatorBefore && <div className="context-menu-separator" role="separator" />}
          <button
            type="button"
            role="menuitem"
            className={`context-menu-item${item.danger ? " context-menu-danger" : ""}`}
            onClick={(e) => {
              e.stopPropagation();
              onClose();
              item.onSelect();
            }}
          >
            {item.icon}
            {item.label}
          </button>
        </Fragment>
      ))}
    </div>,
    document.body,
  );
}
