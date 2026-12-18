import { useCallback, useEffect, useRef, useState, type RefObject } from 'react';

export interface UseDropdownMenuOptions {
  /** Optional external open state control. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** Called whenever the menu transitions from open to closed. */
  onClose?: () => void;
  /** CSS selector for focusable menu items inside `menuRef` (for ArrowUp/Down/Home/End). */
  itemSelector?: string;
  /** Optional selector preferred over the first item when opened via keyboard (e.g. checked radio). */
  initialFocusSelector?: string;
  /** Whether Escape returns focus to `triggerRef`. Defaults to true. */
  returnFocusOnEscape?: boolean;
  /** Whether focus leaving `wrapRef` closes the menu. Defaults to true. */
  closeOnFocusOut?: boolean;
  /** Whether to attach a document-level Escape listener while open. Defaults to true. */
  closeOnEscape?: boolean;
}

const DEFAULT_ITEM_SELECTOR =
  '[role="menuitem"]:not([disabled]), [role="menuitemradio"]:not([disabled]), [role="menuitemcheckbox"]:not([disabled]), [role="option"]:not([disabled])';

/**
 * Shared popover/dropdown dismiss + keyboard roving-focus primitive.
 * Handles outside mousedown/focusin, Escape with `preventDefault()`, focus return,
 * keyboard-open initial focus, and ArrowUp/ArrowDown/Home/End/Tab menu navigation.
 */
export function useDropdownMenu<
  TWrap extends HTMLElement = HTMLDivElement,
  TTrigger extends HTMLElement = HTMLButtonElement,
  TMenu extends HTMLElement = HTMLDivElement,
>(options: UseDropdownMenuOptions = {}) {
  const {
    open: controlledOpen,
    onOpenChange,
    onClose,
    itemSelector = DEFAULT_ITEM_SELECTOR,
    initialFocusSelector,
    returnFocusOnEscape = true,
    closeOnFocusOut = true,
    closeOnEscape = true,
  } = options;

  const [internalOpen, setInternalOpen] = useState(false);
  const isControlled = controlledOpen !== undefined;
  const open = isControlled ? controlledOpen : internalOpen;

  const openRef = useRef(open);
  openRef.current = open;

  const onOpenChangeRef = useRef(onOpenChange);
  onOpenChangeRef.current = onOpenChange;

  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const wrapRef = useRef<TWrap | null>(null);
  const triggerRef = useRef<TTrigger | null>(null);
  const menuRef = useRef<TMenu | null>(null);
  const openedByKeyboardRef = useRef(false);

  const setOpen = useCallback(
    (next: boolean | ((prev: boolean) => boolean)) => {
      const prev = openRef.current;
      const value = typeof next === 'function' ? next(prev) : next;
      if (value === prev) return;
      openRef.current = value;
      if (!isControlled) {
        setInternalOpen(value);
      }
      onOpenChangeRef.current?.(value);
      if (prev && !value) {
        onCloseRef.current?.();
      }
    },
    [isControlled],
  );

  const close = useCallback(
    (restoreFocus = false) => {
      setOpen(false);
      if (restoreFocus) {
        triggerRef.current?.focus({ preventScroll: true });
      }
    },
    [setOpen],
  );

  const toggle = useCallback(
    (e?: React.MouseEvent) => {
      // Preserve keyboard-open flag when Enter/Space synthesizes a button click (e.detail === 0).
      if (e && e.detail > 0) {
        openedByKeyboardRef.current = false;
      }
      setOpen((prev) => !prev);
    },
    [setOpen],
  );

  // Outside click / outside focus / Escape dismissal while open.
  useEffect(() => {
    if (!open) return;

    const handleMouseDown = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };

    const handleFocusIn = (e: FocusEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(returnFocusOnEscape);
      }
    };

    document.addEventListener('mousedown', handleMouseDown);
    if (closeOnFocusOut) {
      document.addEventListener('focusin', handleFocusIn);
    }
    if (closeOnEscape) {
      document.addEventListener('keydown', handleKeyDown);
    }
    return () => {
      document.removeEventListener('mousedown', handleMouseDown);
      if (closeOnFocusOut) {
        document.removeEventListener('focusin', handleFocusIn);
      }
      if (closeOnEscape) {
        document.removeEventListener('keydown', handleKeyDown);
      }
    };
  }, [open, setOpen, close, returnFocusOnEscape, closeOnFocusOut, closeOnEscape]);

  // Move focus into the menu when opened via keyboard.
  useEffect(() => {
    if (!open || !openedByKeyboardRef.current) return;
    openedByKeyboardRef.current = false;
    const rafId = requestAnimationFrame(() => {
      const container = menuRef.current;
      if (!container) return;
      const preferred = initialFocusSelector
        ? container.querySelector<HTMLElement>(initialFocusSelector)
        : null;
      const first = container.querySelector<HTMLElement>(itemSelector);
      (preferred ?? first)?.focus({ preventScroll: true });
    });
    return () => cancelAnimationFrame(rafId);
  }, [open, initialFocusSelector, itemSelector]);

  const handleTriggerKeyDown = useCallback(
    (e: React.KeyboardEvent) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        openedByKeyboardRef.current = true;
        setOpen(true);
      } else if (e.key === 'Enter' || e.key === ' ') {
        openedByKeyboardRef.current = !openRef.current;
      } else if (e.key === 'Escape' && openRef.current) {
        e.preventDefault();
        setOpen(false);
      }
    },
    [setOpen],
  );

  const handleMenuKeyDown = useCallback(
    (e: React.KeyboardEvent, containerRef?: RefObject<HTMLElement | null>) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        close(returnFocusOnEscape);
        return;
      }
      if (e.key === 'Tab') {
        setOpen(false);
        return;
      }
      const container = (containerRef ?? menuRef).current;
      if (!container) return;
      const items = Array.from(container.querySelectorAll<HTMLElement>(itemSelector));
      if (items.length === 0) return;
      const currentIdx = items.indexOf(document.activeElement as HTMLElement);

      const isTextInput =
        document.activeElement instanceof HTMLInputElement ||
        document.activeElement instanceof HTMLTextAreaElement;

      if (e.key === 'ArrowDown') {
        e.preventDefault();
        const next = currentIdx < 0 ? 0 : (currentIdx + 1) % items.length;
        items[next]?.focus({ preventScroll: true });
      } else if (e.key === 'ArrowUp') {
        e.preventDefault();
        const next = currentIdx <= 0 ? items.length - 1 : currentIdx - 1;
        items[next]?.focus({ preventScroll: true });
      } else if (e.key === 'Home' && !isTextInput) {
        e.preventDefault();
        items[0]?.focus({ preventScroll: true });
      } else if (e.key === 'End' && !isTextInput) {
        e.preventDefault();
        items[items.length - 1]?.focus({ preventScroll: true });
      }
    },
    [close, itemSelector, returnFocusOnEscape, setOpen],
  );

  return {
    open,
    setOpen,
    close,
    toggle,
    wrapRef,
    triggerRef,
    menuRef,
    openedByKeyboardRef,
    handleTriggerKeyDown,
    handleMenuKeyDown,
  };
}
