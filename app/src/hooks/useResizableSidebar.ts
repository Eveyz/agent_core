import { useCallback, useRef, useEffect } from 'react';

export function useResizableSidebar(
  initialWidth: number,
  minWidth: number,
  maxWidth: number,
  direction: 'left' | 'right'
) {
  const sidebarRef = useRef<HTMLDivElement>(null);
  const isDragging = useRef(false);
  const startX = useRef(0);
  const startWidth = useRef(initialWidth);
  const overlayRef = useRef<HTMLDivElement | null>(null);

  const cleanupDragRef = useRef<(() => void) | null>(null);

  const onMouseDown = useCallback((e: React.MouseEvent) => {
    e.preventDefault(); // Block native dragging and selection on mousedown
    cleanupDragRef.current?.();

    isDragging.current = true;
    startX.current = e.clientX;

    if (sidebarRef.current) {
      startWidth.current = sidebarRef.current.getBoundingClientRect().width;
    } else {
      startWidth.current = initialWidth;
    }

    // Robustly prevent text selection during drag
    document.body.classList.add('is-resizing');
    window.getSelection()?.removeAllRanges();

    // Create an invisible overlay to intercept all pointer events
    // This fully prevents text selection in contenteditables, textareas, or iframes
    const overlay = document.createElement('div');
    overlay.style.position = 'fixed';
    overlay.style.top = '0';
    overlay.style.left = '0';
    overlay.style.right = '0';
    overlay.style.bottom = '0';
    overlay.style.zIndex = '99999';
    overlay.style.cursor = 'col-resize';
    document.body.appendChild(overlay);
    overlayRef.current = overlay;

    const handleMouseMove = (moveEvent: MouseEvent) => {
      if (!isDragging.current || !sidebarRef.current) return;
      moveEvent.preventDefault();
      const delta = moveEvent.clientX - startX.current;
      let newWidth = startWidth.current;
      if (direction === 'left') {
        newWidth += delta;
      } else {
        newWidth -= delta;
      }
      newWidth = Math.max(minWidth, Math.min(maxWidth, newWidth));
      // Direct DOM manipulation for butter-smooth resizing (avoids full React tree re-render)
      sidebarRef.current.style.width = `${newWidth}px`;
    };

    const cleanup = () => {
      document.removeEventListener('mousemove', handleMouseMove);
      document.removeEventListener('mouseup', cleanup);
      window.removeEventListener('mouseup', cleanup);
      window.removeEventListener('blur', cleanup);
      isDragging.current = false;
      document.body.classList.remove('is-resizing');
      if (overlayRef.current) {
        overlayRef.current.remove();
        overlayRef.current = null;
      }
      if (cleanupDragRef.current === cleanup) {
        cleanupDragRef.current = null;
      }
    };

    cleanupDragRef.current = cleanup;
    // Attach global mouse listeners ONLY while actively dragging.
    document.addEventListener('mousemove', handleMouseMove);
    document.addEventListener('mouseup', cleanup);
    window.addEventListener('mouseup', cleanup);
    window.addEventListener('blur', cleanup);
  }, [direction, initialWidth, maxWidth, minWidth]);

  useEffect(() => {
    return () => {
      cleanupDragRef.current?.();
    };
  }, []);

  return { sidebarRef, onMouseDown };
}

