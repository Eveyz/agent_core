import { memo, useCallback, useEffect, useRef, useState } from 'react';
import { useSelector, useStore } from 'react-redux';
import { useTranslation } from 'react-i18next';
import ArrowRightIcon from 'lucide-react/dist/esm/icons/arrow-right.mjs';
import PencilIcon from 'lucide-react/dist/esm/icons/pencil.mjs';
import Trash2Icon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import ImageIcon from 'lucide-react/dist/esm/icons/image.mjs';
import type { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import {
  selectActiveQueuedMessages,
  selectActiveEditingQueuedId,
  queuedMessageUpdated,
  queuedMessageRemoved,
  queuedMessageEditingSet,
  type QueuedMessage,
} from '../../features/chat/chatSlice';
import { resolveAgentMentions } from './agentMentions';

type ActionHint = 'send' | 'edit' | 'delete' | null;

interface QueuedMessagesTrayProps {
  isProcessing: boolean;
  disabled?: boolean;
  onSendQueuedNow?: (queuedId: string) => void;
}

function summarizeForAria(item: QueuedMessage, fallbackLabel: string): string {
  const compact = item.text.replace(/\s+/g, ' ').trim();
  if (!compact) return fallbackLabel;
  return compact.length > 48 ? `${compact.slice(0, 48)}…` : compact;
}

const QueuedMessagesTrayInner = memo(function QueuedMessagesTrayInner({
  sessionId,
  items,
  editingId,
  isProcessing,
  disabled,
  onSendQueuedNow,
}: {
  sessionId: string;
  items: QueuedMessage[];
  editingId: string | null;
  isProcessing: boolean;
  disabled?: boolean;
  onSendQueuedNow?: (queuedId: string) => void;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();

  const [isOpen, setIsOpen] = useState(true);
  const [draftText, setDraftText] = useState('');
  const [actionHint, setActionHint] = useState<ActionHint>(null);
  const editInputRef = useRef<HTMLTextAreaElement>(null);
  const editBtnRefs = useRef<Map<string, HTMLButtonElement>>(new Map());
  const summaryRef = useRef<HTMLElement>(null);
  const isComposingRef = useRef(false);

  // Sync draft text and focus when entering edit mode for an item.
  useEffect(() => {
    if (!editingId) return;
    const target = items.find((m) => m.id === editingId);
    if (!target) {
      dispatch(queuedMessageEditingSet({ sessionId, id: null }));
      return;
    }
    setDraftText(target.text);
    const raf = requestAnimationFrame(() => {
      const el = editInputRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(el.value.length, el.value.length);
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [editingId, sessionId, dispatch]); // intentionally keyed on editingId change

  // Auto-size inline edit textarea.
  useEffect(() => {
    const el = editInputRef.current;
    if (!el || !editingId) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight, 120)}px`;
  }, [draftText, editingId]);

  const startEdit = useCallback(
    (item: QueuedMessage) => {
      setDraftText(item.text);
      dispatch(queuedMessageEditingSet({ sessionId, id: item.id }));
    },
    [dispatch, sessionId],
  );

  const cancelEdit = useCallback(
    (itemId: string) => {
      dispatch(queuedMessageEditingSet({ sessionId, id: null }));
      requestAnimationFrame(() => {
        editBtnRefs.current.get(itemId)?.focus();
      });
    },
    [dispatch, sessionId],
  );

  const saveEdit = useCallback(
    (item: QueuedMessage) => {
      const trimmed = draftText.trim();
      const hasImages = Boolean(item.images && item.images.length > 0);
      if (!trimmed && !hasImages) return;

      const updatedWorkflowMentions = item.workflowMentions?.filter((m) =>
        trimmed.includes(m.display_token),
      );
      const updatedAgentMentions =
        item.agentMentions && item.agentMentions.length > 0
          ? resolveAgentMentions(trimmed, [], store.getState().agents.agents)
          : undefined;

      dispatch(
        queuedMessageUpdated({
          sessionId,
          id: item.id,
          text: trimmed,
          agentMentions: item.agentMentions ? updatedAgentMentions : undefined,
          workflowMentions: item.workflowMentions ? updatedWorkflowMentions : undefined,
        }),
      );
      requestAnimationFrame(() => {
        editBtnRefs.current.get(item.id)?.focus();
      });
    },
    [dispatch, draftText, sessionId, store],
  );

  const handleDelete = useCallback(
    (itemId: string, index: number) => {
      setActionHint(null);
      const nextFocusTarget =
        items[index + 1]?.id ?? items[index - 1]?.id ?? null;
      dispatch(queuedMessageRemoved({ sessionId, id: itemId }));
      requestAnimationFrame(() => {
        if (nextFocusTarget) {
          editBtnRefs.current.get(nextFocusTarget)?.focus();
        } else {
          summaryRef.current?.focus();
        }
      });
    },
    [dispatch, items, sessionId],
  );

  const handleSendNow = useCallback(
    (itemId: string) => {
      if (disabled) return;
      setActionHint(null);
      if (editingId === itemId) {
        dispatch(queuedMessageEditingSet({ sessionId, id: null }));
      }
      onSendQueuedNow?.(itemId);
    },
    [disabled, dispatch, editingId, onSendQueuedNow, sessionId],
  );

  const subtitleText =
    actionHint === 'send'
      ? isProcessing
        ? t('chat.queuedMessages.hintSendInterrupt', {
            defaultValue: 'Send now — interrupts current reply',
          })
        : t('chat.queuedMessages.hintSendNow', {
            defaultValue: 'Send message now',
          })
      : actionHint === 'edit'
        ? t('chat.queuedMessages.hintEdit', {
            defaultValue: 'Edit queued message',
          })
        : actionHint === 'delete'
          ? t('chat.queuedMessages.hintDelete', {
              defaultValue: 'Remove from queue',
            })
          : isProcessing
            ? t('chat.queuedMessages.subtitleWorking', {
                defaultValue: 'Sends after agent finishes working',
              })
            : t('chat.queuedMessages.subtitlePaused', {
                defaultValue: 'Paused — click send to resume',
              });

  return (
    <details
      className="queued-messages-tray"
      open={isOpen}
      onToggle={(e) => setIsOpen(e.currentTarget.open)}
    >
      <summary ref={summaryRef} className="queued-tray-summary">
        <span className="queued-tray-header-left">
          <span className="queued-tray-title">
            {t('chat.queuedMessages.title', { defaultValue: 'Queued Messages' })}
          </span>
          <span className="queued-tray-count">{items.length}</span>
          <span
            className={`queued-tray-subtitle${actionHint === 'send' && isProcessing ? ' is-interrupt-hint' : ''}`}
          >
            {subtitleText}
          </span>
        </span>
        <ChevronDownIcon
          size={14}
          aria-hidden="true"
          className="queued-tray-chevron"
        />
      </summary>

      <ol className="queued-tray-list" role="list">
        {items.map((item, idx) => {
          const isEditing = editingId === item.id;
          const imageCount = item.images?.length ?? 0;
          const imageOnlyFallback = t('chat.queuedMessages.imageCount', {
            count: imageCount,
            defaultValue: imageCount === 1 ? '1 image' : `${imageCount} images`,
          });
          const ariaSummary = summarizeForAria(item, imageOnlyFallback);
          const canSave = draftText.trim().length > 0 || imageCount > 0;

          return (
            <li
              key={item.id}
              className={`queued-tray-item${isEditing ? ' is-editing' : ''}`}
            >
              {isEditing ? (
                <div className="queued-item-edit-row">
                  <textarea
                    ref={editInputRef}
                    className="queued-item-edit-input"
                    value={draftText}
                    rows={1}
                    aria-label={t('chat.queuedMessages.editInputLabel', {
                      index: idx + 1,
                      defaultValue: `Edit queued message ${idx + 1}`,
                    })}
                    onChange={(e) => setDraftText(e.target.value)}
                    onCompositionStart={() => {
                      isComposingRef.current = true;
                    }}
                    onCompositionEnd={() => {
                      isComposingRef.current = false;
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Escape') {
                        e.preventDefault();
                        e.stopPropagation();
                        cancelEdit(item.id);
                        return;
                      }
                      if (
                        e.key === 'Enter' &&
                        !e.shiftKey &&
                        !e.nativeEvent.isComposing &&
                        !isComposingRef.current
                      ) {
                        e.preventDefault();
                        e.stopPropagation();
                        saveEdit(item);
                      }
                    }}
                  />
                  <div className="queued-item-actions">
                    <button
                      type="button"
                      className="queued-item-btn queued-item-btn-save"
                      disabled={!canSave}
                      onClick={() => saveEdit(item)}
                      aria-label={t('chat.queuedMessages.saveEdit', {
                        index: idx + 1,
                        defaultValue: `Save queued message ${idx + 1}`,
                      })}
                    >
                      <CheckIcon size={14} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="queued-item-btn"
                      onClick={() => cancelEdit(item.id)}
                      aria-label={t('chat.queuedMessages.cancelEdit', {
                        index: idx + 1,
                        defaultValue: `Cancel editing queued message ${idx + 1}`,
                      })}
                    >
                      <XIcon size={14} aria-hidden="true" />
                    </button>
                  </div>
                </div>
              ) : (
                <>
                  <div className="queued-item-body">
                    <span className="queued-item-text">
                      {item.text || imageOnlyFallback}
                    </span>
                    {imageCount > 0 && item.text && (
                      <span className="queued-item-attachments">
                        <ImageIcon size={11} aria-hidden="true" />
                        <span>{imageCount}</span>
                      </span>
                    )}
                  </div>
                  <div className="queued-item-actions">
                    <button
                      type="button"
                      className="queued-item-btn queued-item-btn-send"
                      disabled={disabled || !onSendQueuedNow}
                      onClick={() => handleSendNow(item.id)}
                      onMouseEnter={() => setActionHint('send')}
                      onMouseLeave={() => setActionHint(null)}
                      onFocus={() => setActionHint('send')}
                      onBlur={() => setActionHint(null)}
                      aria-label={
                        isProcessing
                          ? t('chat.queuedMessages.sendNowInterruptAria', {
                              index: idx + 1,
                              text: ariaSummary,
                              defaultValue: `Send queued message ${idx + 1} now and interrupt current reply: ${ariaSummary}`,
                            })
                          : t('chat.queuedMessages.sendNowAria', {
                              index: idx + 1,
                              text: ariaSummary,
                              defaultValue: `Send queued message ${idx + 1} now: ${ariaSummary}`,
                            })
                      }
                    >
                      <ArrowRightIcon size={14} aria-hidden="true" />
                    </button>
                    <button
                      ref={(node) => {
                        if (node) editBtnRefs.current.set(item.id, node);
                        else editBtnRefs.current.delete(item.id);
                      }}
                      type="button"
                      className="queued-item-btn"
                      onClick={() => startEdit(item)}
                      onMouseEnter={() => setActionHint('edit')}
                      onMouseLeave={() => setActionHint(null)}
                      onFocus={() => setActionHint('edit')}
                      onBlur={() => setActionHint(null)}
                      aria-label={t('chat.queuedMessages.editAria', {
                        index: idx + 1,
                        text: ariaSummary,
                        defaultValue: `Edit queued message ${idx + 1}: ${ariaSummary}`,
                      })}
                    >
                      <PencilIcon size={13} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="queued-item-btn queued-item-btn-delete"
                      onClick={() => handleDelete(item.id, idx)}
                      onMouseEnter={() => setActionHint('delete')}
                      onMouseLeave={() => setActionHint(null)}
                      onFocus={() => setActionHint('delete')}
                      onBlur={() => setActionHint(null)}
                      aria-label={t('chat.queuedMessages.deleteAria', {
                        index: idx + 1,
                        text: ariaSummary,
                        defaultValue: `Delete queued message ${idx + 1}: ${ariaSummary}`,
                      })}
                    >
                      <Trash2Icon size={13} aria-hidden="true" />
                    </button>
                  </div>
                </>
              )}
            </li>
          );
        })}
      </ol>
    </details>
  );
});

export const QueuedMessagesTray = memo(function QueuedMessagesTray({
  isProcessing,
  disabled,
  onSendQueuedNow,
}: QueuedMessagesTrayProps) {
  const sessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const items = useSelector(selectActiveQueuedMessages);
  const editingId = useSelector(selectActiveEditingQueuedId);

  if (!sessionId || items.length === 0) return null;

  return (
    <QueuedMessagesTrayInner
      sessionId={sessionId}
      items={items}
      editingId={editingId}
      isProcessing={isProcessing}
      disabled={disabled}
      onSendQueuedNow={onSendQueuedNow}
    />
  );
});

export default QueuedMessagesTray;
