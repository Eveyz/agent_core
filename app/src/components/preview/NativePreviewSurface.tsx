import { memo, useEffect, useRef, useState } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { Webview } from '@tauri-apps/api/webview';
import { PhysicalPosition, PhysicalSize } from '@tauri-apps/api/dpi';

interface NativePreviewSurfaceProps {
  previewId: string;
  url: string;
  visible: boolean;
}

export const NativePreviewSurface = memo(function NativePreviewSurface({
  previewId,
  url,
  visible,
}: NativePreviewSurfaceProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const [useIframeFallback, setUseIframeFallback] = useState(false);
  const webviewLabel = `preview-${previewId}`;

  useEffect(() => {
    if (!visible || useIframeFallback) return;

    let disposed = false;
    let created = false;
    let webview: Webview | null = null;
    let creationTimeout: number | null = null;
    let resizeRafId: number | null = null;

    const readBounds = () => {
      const el = containerRef.current;
      if (!el) return null;
      const rect = el.getBoundingClientRect();
      const scale = window.devicePixelRatio || 1;
      return {
        x: Math.round(rect.left * scale),
        y: Math.round(rect.top * scale),
        width: Math.max(1, Math.round(rect.width * scale)),
        height: Math.max(1, Math.round(rect.height * scale)),
      };
    };

    const mount = async () => {
      try {
        const appWindow = getCurrentWindow();
        const bounds = readBounds();
        if (!bounds || disposed) return;

        const instance = new Webview(appWindow, webviewLabel, {
          url,
          x: bounds.x,
          y: bounds.y,
          width: bounds.width,
          height: bounds.height,
        });
        webview = instance;

        await new Promise<void>((resolve, reject) => {
          creationTimeout = window.setTimeout(() => reject(new Error('webview timeout')), 5000);
          void instance.once('tauri://created', () => {
            if (creationTimeout !== null) {
              window.clearTimeout(creationTimeout);
              creationTimeout = null;
            }
            created = true;
            resolve();
          });
          void instance.once('tauri://error', (e) => {
            if (creationTimeout !== null) {
              window.clearTimeout(creationTimeout);
              creationTimeout = null;
            }
            reject(e);
          });
        });

        // If unmounted while awaiting native creation, close cleanly now that it exists.
        if (disposed) {
          void instance.close().catch(() => undefined);
        }
      } catch {
        if (!disposed) {
          setUseIframeFallback(true);
        }
      }
    };

    void mount();

    const syncGeometry = () => {
      resizeRafId = null;
      if (disposed || !webview || !created) return;
      const bounds = readBounds();
      if (!bounds) return;
      void (async () => {
        try {
          if (disposed || !webview) return;
          await webview.setPosition(new PhysicalPosition(bounds.x, bounds.y));
          if (disposed || !webview) return;
          await webview.setSize(new PhysicalSize(bounds.width, bounds.height));
        } catch {
          // ignore transient geometry errors
        }
      })();
    };

    const resizeObserver = new ResizeObserver(() => {
      if (disposed || resizeRafId !== null) return;
      resizeRafId = requestAnimationFrame(syncGeometry);
    });

    const el = containerRef.current;
    if (el) resizeObserver.observe(el);

    return () => {
      disposed = true;
      if (creationTimeout !== null) {
        window.clearTimeout(creationTimeout);
        creationTimeout = null;
      }
      if (resizeRafId !== null) {
        cancelAnimationFrame(resizeRafId);
        resizeRafId = null;
      }
      resizeObserver.disconnect();
      if (created && webview) {
        void webview.close().catch(() => undefined);
      }
    };
  }, [previewId, url, visible, useIframeFallback, webviewLabel]);

  return (
    <div ref={containerRef} className="preview-surface">
      {useIframeFallback && visible ? (
        <iframe
          key={url}
          src={url}
          title="Live preview"
          className="preview-iframe"
          sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-downloads"
          referrerPolicy="no-referrer"
          allow="clipboard-read 'none'; clipboard-write 'none'; camera 'none'; microphone 'none'; geolocation 'none'"
        />
      ) : (
        <div className="preview-surface-placeholder">Loading preview…</div>
      )}
    </div>
  );
});
