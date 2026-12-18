import { memo, useState, useEffect, useCallback, useRef } from 'react';
import { useSelector } from 'react-redux';
import { invoke } from '@tauri-apps/api/core';
import type { RootState } from '../../store';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import Edit2Icon from 'lucide-react/dist/esm/icons/edit-2.mjs';
import RotateCwIcon from 'lucide-react/dist/esm/icons/rotate-cw.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import type { ChatEntry } from '../../features/chat/chatSlice';
import { ImageLightbox } from './ImageLightbox';
import { useCopyFeedback } from '../../hooks/useCopyFeedback';
import { ByteLruCache, utf16Bytes } from '../../utils/byteLruCache';
import { registerMemoryTrimmer } from '../../utils/memoryPressure';

const flexColumnEnd = { display: 'flex', flexDirection: 'column' as const, alignItems: 'flex-end', gap: '6px' };
const flexRowMeta = { display: 'flex', gap: '12px', color: 'var(--text-tertiary)', fontSize: '11px', paddingRight: '4px' };
const cursorPointer = { cursor: 'pointer' as const };

// Byte-budgeted LRU cache (16 MB max) so LazyEntry scroll remounts don't re-read
// attachment files from disk without allowing 50 multi-MB base64 data URLs to bloat RAM.
const attachmentDataUrlCache = new ByteLruCache<string>({
  maxBytes: 16 * 1024 * 1024,
  maxEntries: 50,
  sizeOf: utf16Bytes,
});

registerMemoryTrimmer((ratio) => attachmentDataUrlCache.trimToRatio(ratio));

function getCachedAttachmentDataUrl(reference: string): string | undefined {
  return attachmentDataUrlCache.get(reference);
}

function setCachedAttachmentDataUrl(reference: string, dataUrl: string): void {
  attachmentDataUrlCache.set(reference, dataUrl);
}

/** Leaf retry button that subscribes to `isProcessing` so historical UserRows never re-render on turn start/end. */
const UserRetryAction = memo(function UserRetryAction({
  entryId,
  onRetry,
}: {
  entryId: string;
  onRetry?: (entryId: string, editedText?: string) => void;
}) {
  const isProcessing = useSelector((state: RootState) => {
    const sid = state.project?.activeSessionId;
    return sid ? Boolean(state.chat?.processing?.[sid]) : false;
  });
  return (
    <RotateCwIcon
      size={12}
      style={{ ...cursorPointer, opacity: isProcessing ? 0.4 : 1 }}
      onClick={isProcessing ? undefined : () => onRetry?.(entryId)}
    />
  );
});

export const UserRow = memo(function UserRow({ entry, onRetry, hideActions }: {
  entry: ChatEntry;
  onRetry?: (entryId: string, editedText?: string) => void;
  hideActions?: boolean;
}) {
  const [editing, setEditing] = useState(false);
  const [editText, setEditText] = useState('');
  const { copied, copy } = useCopyFeedback(1500);
  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null);
  const [resolvedPreviews, setResolvedPreviews] = useState<Record<string, string>>(() => {
    const initial: Record<string, string> = {};
    for (const img of entry.images ?? []) {
      if (img.previewUrl) {
        initial[img.id] = img.previewUrl;
      } else {
        const reference = img.url || img.path;
        const cached = reference ? getCachedAttachmentDataUrl(reference) : undefined;
        if (cached) initial[img.id] = cached;
      }
    }
    return initial;
  });

  useEffect(() => {
    const imgs = entry.images;
    if (!imgs || imgs.length === 0) return;
    let cancelled = false;
    const resolve = async () => {
      const next: Record<string, string> = {};
      let needsStateUpdate = false;
      for (const img of imgs) {
        if (img.previewUrl) {
          next[img.id] = img.previewUrl;
          continue;
        }
        const reference = img.url || img.path;
        if (!reference) continue;
        const cached = getCachedAttachmentDataUrl(reference);
        if (cached) {
          next[img.id] = cached;
          continue;
        }
        try {
          const dataUrl = await invoke<string>('read_attachment_data_url', { path: reference });
          setCachedAttachmentDataUrl(reference, dataUrl);
          if (!cancelled) {
            next[img.id] = dataUrl;
            needsStateUpdate = true;
          }
        } catch {
          // ignore missing attachments
        }
      }
      if (!cancelled) {
        setResolvedPreviews((prev) => {
          if (!needsStateUpdate && Object.keys(next).every((k) => prev[k] === next[k])) {
            return prev;
          }
          return next;
        });
      }
    };
    void resolve();
    return () => { cancelled = true; };
  }, [entry.images]);

  const confirmEdit = () => {
    const trimmed = editText.trim();
    const hasImages = (entry.images?.length ?? 0) > 0;
    if (!trimmed && !hasImages) return;
    setEditing(false);
    onRetry?.(entry.id, trimmed);
  };

  const startEdit = () => {
    setEditText(entry.text ?? '');
    setEditing(true);
  };

  const cancelEdit = () => {
    setEditing(false);
  };

  const handleCopy = () => {
    void copy(entry.text ?? '');
  };

  const animateIn = useRef(
    Boolean(entry.createdAt && Date.now() - entry.createdAt < 1500),
  ).current;

  const handleCloseLightbox = useCallback(() => {
    setLightboxSrc(null);
  }, []);

  if (editing) {
    return (
      <div className="message-row user-row user-row-editing">
        <textarea
          className="user-msg-edit"
          value={editText}
          onChange={(e) => setEditText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); confirmEdit(); }
            if (e.key === 'Escape') { e.preventDefault(); cancelEdit(); }
          }}
          autoFocus
        />
        <div style={{ ...flexRowMeta, justifyContent: 'flex-end' }}>
          <span style={cursorPointer} onClick={confirmEdit}>
            <CheckIcon size={12} /> Send
          </span>
          <span style={cursorPointer} onClick={cancelEdit}>
            <XIcon size={12} /> Cancel
          </span>
        </div>
      </div>
    );
  }

  const images = entry.images ?? [];

  return (
    <div className={`message-row user-row${animateIn ? ' message-enter' : ''}`}>
      <ImageLightbox src={lightboxSrc} onClose={handleCloseLightbox} />
      <div style={flexColumnEnd}>
        {images.length > 0 && (
          <div className="user-msg-images">
            {images.map((img) => {
              const src = resolvedPreviews[img.id] || img.previewUrl;
              if (!src) return null;
              return (
                <button
                  key={img.id}
                  type="button"
                  className="user-msg-image-thumb"
                  onClick={() => setLightboxSrc(src)}
                  aria-label="View image"
                >
                  <img src={src} alt="" />
                </button>
              );
            })}
          </div>
        )}
        {entry.text?.trim() ? (
          <div className="user-msg">{entry.text.trimEnd()}</div>
        ) : null}
        <div style={flexRowMeta}>
          <span style={cursorPointer} onClick={handleCopy}>
            {copied ? '✓ Copied' : <><CopyIcon size={12} /></>}
          </span>
          {!hideActions && (
            <>
              <Edit2Icon size={12} style={cursorPointer} onClick={startEdit} />
              <UserRetryAction entryId={entry.id} onRetry={onRetry} />
            </>
          )}
        </div>
      </div>
    </div>
  );
});
