import { useState, useRef, useCallback, useEffect, useMemo, memo } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { RootState } from '../../store';
import { selectActiveSessionMeta } from '../../features/project/projectSlice';
import LayersIcon from 'lucide-react/dist/esm/icons/layers.mjs';
import ArrowRightIcon from 'lucide-react/dist/esm/icons/arrow-right.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import TerminalSquareIcon from 'lucide-react/dist/esm/icons/terminal-square.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import ChevronUpIcon from 'lucide-react/dist/esm/icons/chevron-up.mjs';
import FolderIcon from 'lucide-react/dist/esm/icons/folder.mjs';
import FileIcon from 'lucide-react/dist/esm/icons/file.mjs';
import FileCodeIcon from 'lucide-react/dist/esm/icons/file-code.mjs';
import FileJsonIcon from 'lucide-react/dist/esm/icons/file-json.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import ImageIcon from 'lucide-react/dist/esm/icons/image.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import SquareIcon from 'lucide-react/dist/esm/icons/square.mjs';
import ZapIcon from 'lucide-react/dist/esm/icons/zap.mjs';
import ClockIcon from 'lucide-react/dist/esm/icons/clock.mjs';
import MessageSquareIcon from 'lucide-react/dist/esm/icons/message-square.mjs';
import BookOpenIcon from 'lucide-react/dist/esm/icons/book-open.mjs';
import TargetIcon from 'lucide-react/dist/esm/icons/target.mjs';
import WorkflowIcon from 'lucide-react/dist/esm/icons/workflow.mjs';
import BotIcon from 'lucide-react/dist/esm/icons/bot.mjs';
import Trash2Icon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import Minimize2Icon from 'lucide-react/dist/esm/icons/minimize-2.mjs';
import HelpCircleIcon from 'lucide-react/dist/esm/icons/help-circle.mjs';
import TodoPanel from './TodoPanel';
import GoalBanner from './GoalBanner';
import { ImageLightbox } from './ImageLightbox';
import {
  fileToPendingImage,
  revokePendingImages,
  type PendingImage,
  type SendPayload,
  type AgentMentionPayload,
  type WorkflowMentionPayload,
} from './imageAttachments';
import { resolveAgentMentions } from './agentMentions';
import { resolveWorkflowMentions } from './workflowMentions';
import { resolveSupportsImages } from '../../utils/modelCapabilities';

import { 
  SiJavascript, SiTypescript, SiReact, SiPython, SiGo, SiCss, SiHtml5, SiRust 
} from 'react-icons/si';

import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { AddContextMenu } from './AddContextMenu';
import { ModelSelector } from './ModelSelector';
import { PermissionSelector } from './PermissionSelector';
import ModeSelector from './ModeSelector';
import { ContextUsagePopover } from './ContextUsagePopover';
import { useAutocomplete } from '../../hooks/useAutocomplete';
import { useGitBranch } from '../../hooks/useGitBranch';
import { useSessionDraft } from '../../hooks/useSessionDraft';
import { useTurnCount, useCacheHitRate, useTokenSpeed, formatTokenSpeed } from '../../hooks/useTokenCount';

export const ChatInput = memo(function ChatInput({
  isProcessing,
  onSend,
  onAbort,
  currentModel,
  onSteer,
  onBtwQuery,
  disabled,
  disabledMessage,
  pendingSteerCount = 0,
}: {
  isProcessing: boolean;
  onSend: (payload: SendPayload) => void;
  onAbort: () => void;
  currentModel: string;
  onSteer?: (message: string) => void;
  onBtwQuery?: (question: string) => void;
  disabled?: boolean;
  disabledMessage?: string;
  pendingSteerCount?: number;
}) {
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const overlayRef = useRef<HTMLPreElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const isComposingRef = useRef(false);
  const dropdownRef = useRef<HTMLDivElement>(null);
  const [showSteerQueue, setShowSteerQueue] = useState(false);
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null);
  const [selectedAgentMentions, setSelectedAgentMentions] = useState<
    Array<AgentMentionPayload & { token: string }>
  >([]);
  const [selectedWorkflowMentions, setSelectedWorkflowMentions] = useState<
    Array<WorkflowMentionPayload & { token: string }>
  >([]);

  const activeProjectId = useSelector((state: RootState) => state.project.activeProjectId);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const projects = useSelector((state: RootState) => state.project.projects);
  const activeProject = projects.find((p) => p.id === activeProjectId);
  const activeSession = useSelector(selectActiveSessionMeta);
  const effectiveWorkspacePath = activeSession?.cwd || activeProject?.path;
  const isIsolatedSession = activeSession?.workspace_mode === 'isolated';
  const steerQueue = useSelector((state: RootState) => state.chat.steerQueue[state.project.activeSessionId ?? '']);
  const config = useSelector((state: RootState) => state.settings.config);
  const agents = useSelector((state: RootState) => state.agents.agents);
  const supportsImages = useMemo(() => {
    const slash = currentModel.indexOf('/');
    if (slash >= 0 && config) {
      const provider = config.providers[currentModel.slice(0, slash)];
      const entry = provider?.models[currentModel.slice(slash + 1)];
      if (entry) {
        return resolveSupportsImages(entry.model_id, entry.supports_images);
      }
    }
    return resolveSupportsImages(currentModel);
  }, [currentModel, config]);

  const { input, setInput, clearDraft } = useSessionDraft(activeSessionId);

  useEffect(() => {
    const prefill = (event: Event) => {
      const text = (event as CustomEvent<string>).detail;
      if (typeof text !== 'string') return;
      setInput(text);
      requestAnimationFrame(() => textareaRef.current?.focus());
    };
    window.addEventListener('agverse:composer-prefill', prefill);
    return () => window.removeEventListener('agverse:composer-prefill', prefill);
  }, [setInput]);

  const {
    showAutocomplete,
    autocompleteItems,
    selectedIndex,
    setSelectedIndex,
    insertAutocompleteItem,
    closeAutocomplete,
    handleAutocompleteKeydown,
    handleMentionBackspace,
    handleChange,
    highlightedTokens,
  } = useAutocomplete(
    input,
    setInput,
    textareaRef,
    effectiveWorkspacePath,
    activeProjectId ?? undefined,
    activeProjectId === '__adhoc_chat__',
    agents,
    useCallback((mention: { agentId: string; revisionId: string; token: string }) => {
      setSelectedAgentMentions((current) => {
        if (current.some((item) => item.agent_id === mention.agentId)) return current;
        return [...current, {
          agent_id: mention.agentId,
          revision_id: mention.revisionId,
          token: mention.token,
        }];
      });
    }, []),
    useCallback((mention: {
      workflowId: string;
      revisionId: string;
      scope: string;
      token: string;
    }) => {
      setSelectedWorkflowMentions((current) => {
        if (current.some((item) => item.workflow_id === mention.workflowId)) return current;
        return [...current, {
          workflow_id: mention.workflowId,
          revision_id: mention.revisionId,
          scope: mention.scope,
          display_token: mention.token,
          token: mention.token,
        }];
      });
    }, []),
  );

  const {
    branches,
    activeBranch,
    branchError,
    isGitRepo,
    showBranchDropdown,
    setShowBranchDropdown,
    branchDropdownRef,
    handleSwitchBranch,
  } = useGitBranch(effectiveWorkspacePath);

  useEffect(() => {
    if (activeSessionId || activeProjectId) {
      setTimeout(() => {
        textareaRef.current?.focus();
      }, 150);
    }
  }, [activeSessionId, activeProjectId]);

  const handleSend = useCallback(() => {
    const trimmed = input.trim();
    if (!trimmed && pendingImages.length === 0) return;

    // /btw and /learn bypass the isProcessing gate (side-channel, parallel with the main run)
    if (trimmed === '/btw' || trimmed.startsWith('/btw ')) {
      const question = trimmed === '/btw' ? '' : trimmed.slice(5).trim();
      if (question) { clearDraft(); onBtwQuery?.(question); closeAutocomplete(); }
      return;
    }

    if (isProcessing) return;
    const images = pendingImages;
    const agentMentions = resolveAgentMentions(input, selectedAgentMentions, agents);
    const workflowMentions = resolveWorkflowMentions(input, selectedWorkflowMentions);
    setPendingImages([]);
    setSelectedAgentMentions([]);
    setSelectedWorkflowMentions([]);
    clearDraft();
    onSend({
      text: trimmed,
      images: images.length ? images : undefined,
      agentMentions: agentMentions.length ? agentMentions : undefined,
      workflowMentions: workflowMentions.length ? workflowMentions : undefined,
    });
    closeAutocomplete();
  }, [input, pendingImages, selectedAgentMentions, selectedWorkflowMentions, agents, isProcessing, onSend, onBtwQuery, closeAutocomplete, clearDraft]);

  const addImageFiles = useCallback(async (files: ArrayLike<Blob | File>) => {
    const next: PendingImage[] = [];
    for (const file of Array.from(files)) {
      try {
        next.push(await fileToPendingImage(file));
      } catch {
        // ignore non-image items
      }
    }
    if (next.length === 0) return;
    setPendingImages((prev) => [...prev, ...next]);
  }, []);

  const handlePaste = useCallback(async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    const imageFiles: Blob[] = [];
    for (const item of Array.from(items)) {
      if (item.type.startsWith('image/')) {
        const blob = item.getAsFile();
        if (blob) imageFiles.push(blob);
      }
    }
    if (imageFiles.length === 0) return;
    e.preventDefault();
    await addImageFiles(imageFiles);
  }, [addImageFiles]);

  const handleFilePick = useCallback(async (e: React.ChangeEvent<HTMLInputElement>) => {
    const files = e.target.files;
    if (files?.length) await addImageFiles(files);
    e.target.value = '';
  }, [addImageFiles]);

  const insertContextTokens = useCallback(
    (tokens: string[]) => {
      if (tokens.length === 0) return;
      const el = textareaRef.current;
      const cursor = el?.selectionStart ?? input.length;
      const before = input.slice(0, cursor);
      const after = input.slice(cursor);
      const needsLeadingSpace = before.length > 0 && !/\s$/.test(before);
      const inserted = `${needsLeadingSpace ? ' ' : ''}${tokens.join(' ')} `;
      const next = `${before}${inserted}${after}`;
      const nextPos = before.length + inserted.length;
      setInput(next);
      requestAnimationFrame(() => {
        if (textareaRef.current) {
          textareaRef.current.focus();
          textareaRef.current.setSelectionRange(nextPos, nextPos);
        }
      });
    },
    [input, setInput],
  );

  const formatPickedContextPath = useCallback(
    (pickedPath: string, isDir: boolean): string => {
      const cleanPicked = pickedPath.replace(/\\/g, '/').replace(/\/+$/, '');
      const cleanWs = effectiveWorkspacePath?.replace(/\\/g, '/').replace(/\/+$/, '');
      let display = cleanPicked;
      if (cleanWs && (cleanPicked === cleanWs || cleanPicked.startsWith(`${cleanWs}/`))) {
        display = cleanPicked.slice(cleanWs.length + 1) || '.';
      }
      const suffix = isDir && !display.endsWith('/') ? '/' : '';
      if (/\s/.test(display)) {
        return `\`${display}${suffix}\``;
      }
      return `@${display}${suffix}`;
    },
    [effectiveWorkspacePath],
  );

  const handlePickContextFiles = useCallback(async () => {
    try {
      const selected = await openDialog({
        multiple: true,
        directory: false,
        defaultPath: effectiveWorkspacePath || undefined,
      });
      if (!selected) return;
      const paths = Array.isArray(selected) ? selected : [selected];
      const tokens = paths
        .filter((p): p is string => typeof p === 'string' && p.length > 0)
        .map((p) => formatPickedContextPath(p, false));
      insertContextTokens(tokens);
    } catch {
      // Fallback to native file input if Tauri dialog isn't available (e.g. web preview)
      fileInputRef.current?.click();
    }
  }, [effectiveWorkspacePath, formatPickedContextPath, insertContextTokens]);

  const handlePickContextFolder = useCallback(async () => {
    try {
      const selected = await openDialog({
        multiple: false,
        directory: true,
        defaultPath: effectiveWorkspacePath || undefined,
      });
      if (!selected || typeof selected !== 'string') return;
      insertContextTokens([formatPickedContextPath(selected, true)]);
    } catch {
      // Ignore when dialog plugin is unavailable outside Tauri
    }
  }, [effectiveWorkspacePath, formatPickedContextPath, insertContextTokens]);

  const triggerComposerAutocomplete = useCallback(
    (triggerChar: '@' | '/') => {
      const el = textareaRef.current;
      const cursor = el?.selectionStart ?? input.length;
      const before = input.slice(0, cursor);
      const after = input.slice(cursor);

      // Avoid duplicating if cursor is already right after this trigger
      if (before.endsWith(triggerChar) && (before.length === 1 || /\s/.test(before[before.length - 2]))) {
        handleChange(input, cursor);
        requestAnimationFrame(() => {
          textareaRef.current?.focus();
          textareaRef.current?.setSelectionRange(cursor, cursor);
        });
        return;
      }

      const needsLeadingSpace = before.length > 0 && !/\s$/.test(before);
      const insert = `${needsLeadingSpace ? ' ' : ''}${triggerChar}`;
      const next = `${before}${insert}${after}`;
      const nextPos = before.length + insert.length;
      setInput(next);
      handleChange(next, nextPos);
      requestAnimationFrame(() => {
        if (textareaRef.current) {
          textareaRef.current.focus();
          textareaRef.current.setSelectionRange(nextPos, nextPos);
        }
      });
    },
    [handleChange, input, setInput],
  );

  const removePendingImage = useCallback((id: string) => {
    setPendingImages((prev) => {
      const target = prev.find((img) => img.id === id);
      if (target) revokePendingImages([target]);
      return prev.filter((img) => img.id !== id);
    });
  }, []);

  const pendingImagesRef = useRef<PendingImage[]>(pendingImages);
  pendingImagesRef.current = pendingImages;

  useEffect(() => {
    return () => revokePendingImages(pendingImagesRef.current);
  }, []);

  const handleAbort = useCallback(() => {
    onAbort();
  }, [onAbort]);

  const handleKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      // IME composition: Enter confirms the candidate, doesn't send
      if (e.nativeEvent.isComposing || isComposingRef.current) {
        return;
      }

      if (handleAutocompleteKeydown(e)) return;
      if (handleMentionBackspace(e)) return;

      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        if (isProcessing && onSteer) {
          const trimmed = input.trim();
          if (trimmed) {
            onSteer(trimmed);
            clearDraft();
            closeAutocomplete();
          }
        } else {
          handleSend();
        }
      }
    },
    [handleAutocompleteKeydown, handleMentionBackspace, handleSend, isProcessing, onSteer, input, clearDraft, closeAutocomplete]
  );

  const onChange = useCallback(
    (e: React.ChangeEvent<HTMLTextAreaElement>) => {
      const value = e.target.value;
      const cursorPos = e.target.selectionStart;
      setInput(value);
      handleChange(value, cursorPos);
    },
    [handleChange]
  );

  const onCompositionStart = useCallback(() => {
    isComposingRef.current = true;
  }, []);

  const onCompositionEnd = useCallback(() => {
    // Delay clearing the composing flag because some browsers (e.g., Safari/Chrome on macOS)
    // fire `compositionend` immediately BEFORE the `keydown` event for Enter.
    // If we clear it synchronously, the Enter keydown will incorrectly send the message.
    setTimeout(() => {
      isComposingRef.current = false;
    }, 50);
  }, []);

  useEffect(() => {
    setSelectedAgentMentions((current) => {
      const retained = current.filter((mention) => input.includes(mention.token));
      return retained.length === current.length ? current : retained;
    });
  }, [input]);

  const lastHeightInputLenRef = useRef(0);
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    const prevLen = lastHeightInputLenRef.current;
    lastHeightInputLenRef.current = input.length;
    if (!input) {
      if (el.style.height !== '') el.style.height = '';
      return;
    }
    // Avoid synchronous collapse-and-reflow when typing on a single line that hasn't overflowed.
    if (input.length > prevLen && !input.includes('\n') && el.scrollHeight <= el.clientHeight + 2) {
      return;
    }
    el.style.height = 'auto';
    el.style.height = Math.min(el.scrollHeight, 200) + 'px';
  }, [input]);

  const handleTodoSend = useCallback(
    (payload: SendPayload | string) => (typeof payload === 'string' ? onSend({ text: payload }) : onSend(payload)),
    [onSend],
  );

  const handleCloseLightbox = useCallback(() => setLightboxSrc(null), []);

  useEffect(() => {
    if (showAutocomplete && dropdownRef.current) {
      const selected = dropdownRef.current.querySelector('.autocomplete-item.selected') as HTMLElement;
      if (selected) {
        selected.scrollIntoView({ block: 'nearest' });
      }
    }
  }, [selectedIndex, showAutocomplete]);

  const handleScroll = useCallback(() => {
    if (overlayRef.current && textareaRef.current) {
      overlayRef.current.scrollTop = textareaRef.current.scrollTop;
      overlayRef.current.scrollLeft = textareaRef.current.scrollLeft;
    }
  }, []);

  return (
    <div className="input-area">
      <TodoPanel onSend={handleTodoSend} isProcessing={isProcessing} />
      <GoalBanner />
      <ImageLightbox src={lightboxSrc} onClose={handleCloseLightbox} />
      <div className={`input-container${isProcessing ? ' steer-active' : ''}`} style={{ position: 'relative' }}>
        {showAutocomplete && autocompleteItems.length > 0 && (
          <div className="autocomplete-dropdown" ref={dropdownRef}>
            {autocompleteItems.map((item, idx) => (
              <div
                key={item.value + idx}
                className={`autocomplete-item ${idx === selectedIndex ? 'selected' : ''}`}
                onClick={() => insertAutocompleteItem(item)}
                onMouseEnter={() => setSelectedIndex(idx)}
              >
                {item.icon === 'folder' && <FolderIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'file' && <FileIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'file-code' && <FileCodeIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'file-json' && <FileJsonIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'file-text' && <FileTextIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'file-image' && <ImageIcon size={14} color="var(--text-tertiary)" />}
                {item.icon === 'lang-js' && <SiJavascript size={14} color="#f7df1e" />}
                {item.icon === 'lang-ts' && <SiTypescript size={14} color="#3178c6" />}
                {item.icon === 'lang-jsx' && <SiReact size={14} color="#61dafb" />}
                {item.icon === 'lang-tsx' && <SiReact size={14} color="#61dafb" />}
                {item.icon === 'lang-py' && <SiPython size={14} color="#3776ab" />}
                {item.icon === 'lang-go' && <SiGo size={14} color="#00add8" />}
                {item.icon === 'lang-css' && <SiCss size={14} color="#1572b6" />}
                {item.icon === 'lang-rs' && <SiRust size={14} color="#dea584" />}
                {item.icon === 'lang-html' && <SiHtml5 size={14} color="#e34f26" />}
                {item.icon === 'command' && <TerminalSquareIcon size={14} color="var(--accent)" />}
                {item.icon === 'cmd-btw' && <MessageSquareIcon size={14} color="var(--info)" />}
                {item.icon === 'cmd-learn' && <BookOpenIcon size={14} color="var(--amber-500)" />}
                {item.icon === 'cmd-goal' && <TargetIcon size={14} color="var(--danger)" />}
                {item.icon === 'cmd-compact' && <Minimize2Icon size={14} color="var(--accent)" />}
                {item.icon === 'cmd-workflow' && <WorkflowIcon size={14} color="var(--violet-500)" />}
                {item.icon === 'cmd-subagents' && <BotIcon size={14} color="#6366f1" />}
                {item.icon === 'cmd-clear' && <Trash2Icon size={14} color="var(--gray-400)" />}
                {item.icon === 'cmd-help' && <HelpCircleIcon size={14} color="var(--accent)" />}
                {item.icon === 'skill' && <ZapIcon size={14} color="var(--violet-500)" />}
                {item.icon === 'agent' && <BotIcon size={14} color="var(--accent)" />}
                {item.icon === 'workflow' && <WorkflowIcon size={14} color="var(--violet-500)" />}
                <span className="autocomplete-label">{item.label}</span>
                {item.description && (
                  <span style={{ marginLeft: 8, fontSize: 11, opacity: 0.6 }}>{item.description}</span>
                )}
              </div>
            ))}
          </div>
        )}
        {pendingImages.length > 0 && (
          <div className="input-image-strip">
            {pendingImages.map((img) => (
              <div key={img.id} className="input-image-thumb-wrap">
                <button
                  type="button"
                  className="input-image-thumb"
                  onClick={() => setLightboxSrc(img.previewUrl)}
                  aria-label="View image"
                >
                  <img src={img.previewUrl} alt="" />
                </button>
                <button
                  type="button"
                  className="input-image-remove"
                  onClick={() => removePendingImage(img.id)}
                  aria-label="Remove image"
                >
                  <XIcon size={12} />
                </button>
              </div>
            ))}
          </div>
        )}
        {pendingImages.length > 0 && !supportsImages && (
          <div className="input-image-warning">
            Current model does not support images — they will not be sent to the model.
          </div>
        )}
        <div className="chat-input-editor">
          <pre
            ref={overlayRef}
            className="highlight-overlay"
            aria-hidden="true"
          >
            {highlightedTokens.map((tok, i) =>
              tok.type === 'mention'
                ? <span key={i} className="mention-token">{tok.value}</span>
                : tok.value
            )}
            <br />
          </pre>
          <textarea
            ref={textareaRef}
            className="chat-input"
            value={input}
            onChange={onChange}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            onCompositionStart={onCompositionStart}
            onCompositionEnd={onCompositionEnd}
            onScroll={handleScroll}
            autoFocus={!disabled}
            placeholder={disabled ? (disabledMessage || 'Chat is disabled') : isProcessing ? 'Type to steer the agent... (⏎ to inject mid-run)' : 'Ask the agent...  Type @ for files, / for commands'}
            rows={1}
            disabled={disabled}
          />
        </div>
        <input
          ref={fileInputRef}
          type="file"
          accept="image/*"
          multiple
          hidden
          onChange={handleFilePick}
        />
        {!disabled && (
          <div className="input-actions">
          <div className="input-actions-left">
            <AddContextMenu
              onPickFiles={() => void handlePickContextFiles()}
              onPickImages={() => fileInputRef.current?.click()}
              onPickFolder={() => void handlePickContextFolder()}
              onInsertMention={() => triggerComposerAutocomplete('@')}
              onInsertAction={() => triggerComposerAutocomplete('/')}
            />
            <ModelSelector currentModel={currentModel} />
          </div>
          <div className="input-actions-right">
            <ModeSelector />
            <PermissionSelector />
            <ContextUsagePopover />
            {isProcessing ? (
              <div style={{ display: 'flex', gap: '4px', alignItems: 'center' }}>
                {pendingSteerCount > 0 && (
                  <div
                    className="steer-pending-badge"
                    onClick={() => setShowSteerQueue((s) => !s)}
                    title={`${pendingSteerCount} steering message(s) queued`}
                  >
                    <ClockIcon size={11} />
                    <span>{pendingSteerCount} queued</span>
                  </div>
                )}
                {showSteerQueue && pendingSteerCount > 0 && (
                  <div className="steer-queue-preview">
                    {steerQueue.filter((s) => s.status === 'pending').map((s) => (
                      <div key={s.steerId} className="steer-queue-item">
                        <span className="steer-queue-item-text">{s.text}</span>
                      </div>
                    ))}
                  </div>
                )}
                {onSteer && input.trim() && (
                  <button
                    type="button"
                    className="send-btn steer-send-btn"
                    onClick={() => { onSteer(input.trim()); clearDraft(); }}
                    title="Steer — inject this message mid-run"
                    aria-label="Steer — inject this message mid-run"
                  >
                    <ArrowRightIcon size={15} />
                  </button>
                )}
                <button
                  type="button"
                  className="send-btn stop-btn"
                  onClick={handleAbort}
                  title="Stop (Esc)"
                  aria-label="Stop"
                >
                  <SquareIcon size={11} fill="currentColor" />
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="send-btn"
                onClick={handleSend}
                disabled={!input.trim() && pendingImages.length === 0}
                aria-label="Send message"
              >
                <ArrowRightIcon size={15} />
              </button>
            )}
          </div>
        </div>
        )}
      </div>

      {!disabled && (
      <div className="input-footer">
        <div style={{ display: 'flex', alignItems: 'center', gap: '12px' }}>
          {isIsolatedSession && (
            <button
              type="button"
              className="isolated-workspace-pill"
              onClick={() =>
                window.dispatchEvent(
                  new CustomEvent('open-right-sidebar', { detail: { tab: 'review' } }),
                )
              }
              title={activeSession?.cwd || undefined}
            >
              {activeSession?.isolation_kind === 'git_worktree' ? (
                <GitBranchIcon size={10} />
              ) : (
                <LayersIcon size={10} />
              )}
              <span>
                {activeSession?.isolation_kind === 'git_worktree'
                  ? `Worktree · ${activeSession.worktree_branch || 'isolated'}`
                  : 'Isolated Snapshot'}
              </span>
            </button>
          )}
          {!(activeProjectId === '__adhoc_chat__') && isGitRepo && !isIsolatedSession && (
            <div ref={branchDropdownRef} style={{ position: 'relative' }}>
              <span
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: '4px',
                  cursor: 'pointer',
                  color: branchError ? 'var(--danger)' : undefined,
                }}
                onClick={() => setShowBranchDropdown((s) => !s)}
                title={branchError || undefined}
              >
                <GitBranchIcon size={10} />
                {activeBranch || 'none'}
                {showBranchDropdown ? <ChevronUpIcon size={10} /> : <ChevronDownIcon size={10} />}
              </span>
              {showBranchDropdown && (
                <div
                  className="dropdown-menu dropdown-menu-up"
                  style={{ bottom: '24px', left: 0, minWidth: '180px', maxHeight: '240px', overflowY: 'auto' }}
                >
                  {branches.length === 0 && (
                    <div className="dropdown-item" style={{ color: 'var(--text-tertiary)', cursor: 'default' }}>
                      {branchError ? 'Not a git repo' : 'No branches'}
                    </div>
                  )}
                  {branches.map((branch) => (
                    <div
                      key={branch}
                      className={`dropdown-item ${activeBranch === branch ? 'dropdown-item-active' : ''}`}
                      onClick={() => handleSwitchBranch(branch)}
                    >
                      <GitBranchIcon size={12} />
                      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>{branch}</span>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
          <ChatStats />
        </div>
        <div>{isProcessing ? 'Press Esc to stop' : 'Type @ for files, / for commands'}</div>
      </div>
      )}
    </div>
  );
});

export const ChatStats = memo(function ChatStats() {
  const { t } = useTranslation();
  const turnCount = useTurnCount();
  const cacheHitRate = useCacheHitRate();
  const speed = useTokenSpeed();

  const speedText =
    speed.tokensPerSec === null ? '--' : formatTokenSpeed(speed.tokensPerSec);
  const speedTooltip = speed.isLive
    ? t('chat.stats.speedLiveTooltip', { defaultValue: 'Live generation speed' })
    : speed.outputTokens && speed.generationMs
      ? t('chat.stats.speedDetailsTooltip', {
          tokens: speed.outputTokens,
          secs: (speed.generationMs / 1000).toFixed(1),
          defaultValue: `${speed.outputTokens} output tokens in ${(speed.generationMs / 1000).toFixed(1)}s`,
        })
      : undefined;

  return (
    <>
      <span>{t('chat.stats.turns', { count: turnCount })}</span>
      <span>
        {t('chat.stats.cacheHit', {
          pct: cacheHitRate === null ? '--' : `${Math.round(cacheHitRate * 100)}%`,
        })}
      </span>
      <span
        className={speed.isLive ? 'chat-stat-speed is-live' : 'chat-stat-speed'}
        title={speedTooltip}
      >
        {t('chat.stats.speed', {
          speed: speedText,
          defaultValue: `${speedText} tok/s`,
        })}
      </span>
    </>
  );
});
