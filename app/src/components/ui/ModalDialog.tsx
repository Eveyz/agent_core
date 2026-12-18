import {
  useLayoutEffect,
  useRef,
  type CSSProperties,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";

export interface ModalDialogProps {
  open: boolean;
  onClose: () => void;
  /** Backdrop & surface preset matching existing app dialogs. */
  variant?: "modal" | "dialog";
  /**
   * Declarative `<dialog closedby>` behavior:
   * - `"any"` (default): Esc and outside backdrop clicks dismiss
   * - `"closerequest"`: Esc dismisses; backdrop clicks ignored
   * - `"none"`: developer-controlled close (Esc still invokes `onClose` so
   *   unsaved-change confirmations can intercept it)
   */
  closedBy?: "any" | "closerequest" | "none";
  /**
   * When `closedBy="none"`, set true to still invoke `onClose` on backdrop clicks
   * (e.g. to open a "Discard changes?" confirmation).
   */
  notifyOnBackdropClick?: boolean;
  className?: string;
  style?: CSSProperties;
  ariaLabel?: string;
  ariaLabelledBy?: string;
  children: ReactNode;
}

/**
 * Top-layer modal dialog built on the native `<dialog>` element (`showModal()`)
 * and portaled into `document.body`.
 *
 * Combining `showModal()` with a `document.body` portal guarantees modals escape
 * ancestor CSS containment (`contain: layout style` on `.sidebar-scrollable`,
 * chat/agent panels, etc.), `overflow: hidden`, and inherited `user-select: none`,
 * while providing native focus containment, inert background, `::backdrop`, and
 * `closedby="any"` light-dismiss with Safari/WKWebView fallback.
 */
export function ModalDialog({
  open,
  onClose,
  variant = "dialog",
  closedBy = "any",
  notifyOnBackdropClick = false,
  className,
  style,
  ariaLabel,
  ariaLabelledBy,
  children,
}: ModalDialogProps) {
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const closingFromCleanupRef = useRef(false);

  // Effect 1: manage native `<dialog>` top-layer open/close lifecycle only when `open` changes,
  // so updating `closedBy` (e.g. dirty form state) never closes and re-opens the dialog.
  useLayoutEffect(() => {
    if (!open) return;
    const dialog = dialogRef.current;
    if (!dialog) return;

    const nativeModal =
      typeof dialog.showModal === "function" &&
      typeof dialog.close === "function";

    if (nativeModal) {
      if (!dialog.open) {
        try {
          dialog.showModal();
        } catch {
          dialog.setAttribute("open", "");
        }
      }
    } else {
      // Fallback when HTMLDialogElement.showModal is unavailable (e.g. jsdom).
      dialog.setAttribute("open", "");
    }

    return () => {
      closingFromCleanupRef.current = true;
      if (nativeModal && dialog.open) {
        try {
          dialog.close();
        } catch {
          // ignore if detached
        }
      } else {
        dialog.removeAttribute("open");
      }
      closingFromCleanupRef.current = false;
    };
  }, [open]);

  // Effect 2: attach cancel/close/light-dismiss listeners.
  useLayoutEffect(() => {
    if (!open) return;
    const dialog = dialogRef.current;
    if (!dialog) return;

    const nativeModal =
      typeof dialog.showModal === "function" &&
      typeof dialog.close === "function";

    const hasInnerOpenPopover = () =>
      Boolean(dialog.querySelector('[role="menu"], [role="listbox"]'));

    const handleCancel = (event: Event) => {
      if (hasInnerOpenPopover()) {
        event.preventDefault();
        return;
      }
      // Route dismissal through React controlled state so callers can guard
      // unsaved changes before unmounting.
      event.preventDefault();
      onCloseRef.current();
    };

    const handleNativeClose = () => {
      // HTML `<dialog>.close()` queues an async `close` event. Under React.StrictMode
      // (dev mode), mount -> cleanup(`dialog.close()`) -> remount(`dialog.showModal()`)
      // runs synchronously before that queued task fires, so `dialog.open` is already
      // `true` when the stale `close` event arrives — ignore it!
      if (dialog.open || closingFromCleanupRef.current) return;
      onCloseRef.current();
    };

    dialog.addEventListener("cancel", handleCancel);
    dialog.addEventListener("close", handleNativeClose);

    // Mandatory fallback for browsers without `<dialog closedby>` (Safari/WKWebView),
    // and for `closedBy="none"` dialogs that still route backdrop clicks to a guard.
    const supportsClosedBy =
      typeof HTMLDialogElement !== "undefined" &&
      "closedBy" in HTMLDialogElement.prototype;
    const needsPointerLightDismiss =
      (closedBy === "any" && !supportsClosedBy) ||
      (closedBy === "none" && notifyOnBackdropClick);

    const isOutsideDialogBox = (e: PointerEvent | MouseEvent) => {
      const r = dialog.getBoundingClientRect();
      return (
        e.clientX < r.left ||
        e.clientX > r.right ||
        e.clientY < r.top ||
        e.clientY > r.bottom
      );
    };

    let pressedOutside = false;
    const handlePointerDown = (e: PointerEvent) => {
      // Checking both `e.target === dialog` and outside the bounding box avoids
      // closing on padding/gap clicks AND avoids closing on overflowing child popovers.
      pressedOutside = e.target === dialog && isOutsideDialogBox(e);
    };
    const handlePointerUp = (e: PointerEvent) => {
      if (pressedOutside && e.target === dialog && isOutsideDialogBox(e)) {
        pressedOutside = false;
        onCloseRef.current();
        return;
      }
      pressedOutside = false;
    };

    if (needsPointerLightDismiss) {
      dialog.addEventListener("pointerdown", handlePointerDown);
      dialog.addEventListener("pointerup", handlePointerUp);
    }

    // Escape fallback only when native `showModal()` is unavailable (jsdom).
    const handleFallbackKeyDown = (e: KeyboardEvent) => {
      if (e.key !== "Escape" || e.defaultPrevented) return;
      if (hasInnerOpenPopover()) return;
      e.preventDefault();
      e.stopPropagation();
      onCloseRef.current();
    };
    if (!nativeModal) {
      document.addEventListener("keydown", handleFallbackKeyDown);
    }

    return () => {
      dialog.removeEventListener("cancel", handleCancel);
      dialog.removeEventListener("close", handleNativeClose);
      if (needsPointerLightDismiss) {
        dialog.removeEventListener("pointerdown", handlePointerDown);
        dialog.removeEventListener("pointerup", handlePointerUp);
      }
      if (!nativeModal) {
        document.removeEventListener("keydown", handleFallbackKeyDown);
      }
    };
  }, [open, closedBy, notifyOnBackdropClick]);

  if (!open || typeof document === "undefined") return null;

  const classes = [
    "native-modal-dialog",
    variant === "modal"
      ? "native-modal-dialog--modal"
      : "native-modal-dialog--dialog",
    className,
  ]
    .filter(Boolean)
    .join(" ");

  const dialogAttrs = { closedby: closedBy } as Record<string, string>;

  return createPortal(
    <dialog
      ref={dialogRef}
      className={classes}
      style={style}
      aria-label={ariaLabel}
      aria-labelledby={ariaLabelledBy}
      onClick={(e) => e.stopPropagation()}
      {...dialogAttrs}
    >
      {children}
    </dialog>,
    document.body,
  );
}
