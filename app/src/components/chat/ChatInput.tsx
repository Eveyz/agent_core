import {
  useState,
  useRef,
  useCallback,
  useEffect,
  memo,
  forwardRef,
  useImperativeHandle,
} from 'react';
import { useSelector, useStore } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { openRightSidebar, clearComposerPrefill } from '../../features/ui/uiSlice';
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
import QueuedMessagesTray from './QueuedMessagesTray';
import { ImageLightbox } from './ImageLightbox';
import { messageQueued, queuedMessageRemoved } from '../../features/chat/chatSlice';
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
  SiJavascript,
  SiTypescript,
  SiReact,
  SiPython,
  SiGo,
  SiCss,
  SiHtml5,
  SiRust,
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
import {
  useTurnCount,
  useCacheHitRate,
  useTokenSpeed,
  formatTokenSpeed,
} from '../../hooks/useTokenCount';

// ── Isolated editor leaf (owns `input` & autocomplete so typing causes ZERO
//    re-renders of TodoPanel, GoalBanner, toolbar pickers, or footer) ───────

export interface ComposerEditorHandle {
  getText: () => string;
  getSelectedAgentMentions: () => Array<AgentMentionPayload & { token: string }>;
  getSelectedWorkflowMentions: () => Array<WorkflowMentionPayload & { token: string }>;
  clearAfterSubmit: () => void;
  insertTokens: (tokens: string[]) => void;
  triggerAutocomplete: (triggerChar: '@' | '/') => void;
}

interface ComposerEditorProps {
  activeSessionId: string | null;
  activeProjectId: string | null;
  effectiveWorkspacePath?: string;
  isProcessing: boolean;
  disabled?: boolean;
  disabledMessage?: string;
  onHasTextChange: (hasText: boolean) => void;
  onSubmit: () => void;
  onPaste: (e: React.ClipboardEvent<HTMLTextAreaElement>) => void;
}

const ComposerEditor = memo(
  forwardRef<ComposerEditorHandle, ComposerEditorProps>(function ComposerEditor(
    {
      activeSessionId,
      activeProjectId,
      effectiveWorkspacePath,
      isProcessing,
      disabled,
      disabledMessage,
      onHasTextChange,
      onSubmit,
      onPaste,
    },
    ref,
  ) {
    const { t } = useTranslation();
    const dispatch = useAppDispatch();
    const agents = useSelector((state: RootState) => state.agents.agents);
    const composerPrefill = useSelector((state: RootState) => state.ui?.composerPrefill ?? null);

    const textareaRef = useRef<HTMLTextAreaElement>(null);
    const overlayRef = useRef<HTMLPreElement>(null);
    const dropdownRef = useRef<HTMLDivElement>(null);
    const isComposingRef = useRef(false);
    const compositionTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const focusTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const prefillFocusRafRef = useRef<number | null>(null);

    const [selectedAgentMentions, setSelectedAgentMentions] = useState<
      Array<AgentMentionPayload & { token: string }>
    >([]);
    const [selectedWorkflowMentions, setSelectedWorkflowMentions] = useState<
      Array<WorkflowMentionPayload & { token: string }>
    >([]);

    const { input, setInput, clearDraft } = useSessionDraft(activeSessionId);
    const inputRef = useRef(input);
    inputRef.current = input;
    const selectedAgentMentionsRef = useRef(selectedAgentMentions);
    selectedAgentMentionsRef.current = selectedAgentMentions;
    const selectedWorkflowMentionsRef = useRef(selectedWorkflowMentions);
    selectedWorkflowMentionsRef.current = selectedWorkflowMentions;

    // Notify parent ONLY when input crosses empty <-> non-empty boundary.
    const hasText = input.trim().length > 0;
    const prevHasTextRef = useRef<boolean | null>(null);
    useEffect(() => {
      if (prevHasTextRef.current !== hasText) {
        prevHasTextRef.current = hasText;
        onHasTextChange(hasText);
      }
    }, [hasText, onHasTextChange]);

    useEffect(() => {
      if (!composerPrefill) return;
      setInput(composerPrefill.text);
      dispatch(clearComposerPrefill());
      if (prefillFocusRafRef.current !== null) {
        cancelAnimationFrame(prefillFocusRafRef.current);
      }
      prefillFocusRafRef.current = requestAnimationFrame(() => {
        prefillFocusRafRef.current = null;
        textareaRef.current?.focus();
      });
    }, [composerPrefill, setInput, dispatch]);

    const handleAgentMentionAdded = useCallback(
      (mention: { agentId: string; revisionId: string; token: string }) => {
        setSelectedAgentMentions((current) => {
          if (current.some((item) => item.agent_id === mention.agentId)) return current;
          return [
            ...current,
            {
              agent_id: mention.agentId,
              revision_id: mention.revisionId,
              token: mention.token,
            },
          ];
        });
      },
      [],
    );

    const handleWorkflowMentionAdded = useCallback(
      (mention: {
        workflowId: string;
        revisionId: string;
        scope: string;
        token: string;
      }) => {
        setSelectedWorkflowMentions((current) => {
          if (current.some((item) => item.workflow_id === mention.workflowId)) return current;
          return [
            ...current,
            {
              workflow_id: mention.workflowId,
              revision_id: mention.revisionId,
              scope: mention.scope,
              display_token: mention.token,
              token: mention.token,
            },
          ];
        });
      },
      [],
    );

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
      handleAgentMentionAdded,
      handleWorkflowMentionAdded,
    );

    useImperativeHandle(
      ref,
      () => ({
        getText: () => inputRef.current,
        getSelectedAgentMentions: () => selectedAgentMentionsRef.current,
        getSelectedWorkflowMentions: () => selectedWorkflowMentionsRef.current,
        clearAfterSubmit: () => {
          setSelectedAgentMentions([]);
          setSelectedWorkflowMentions([]);
          clearDraft();
          closeAutocomplete();
        },
        insertTokens: (tokens: string[]) => {
          if (tokens.length === 0) return;
          const el = textareaRef.current;
          const cur = inputRef.current;
          const cursor = el?.selectionStart ?? cur.length;
          const before = cur.slice(0, cursor);
          const after = cur.slice(cursor);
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
        triggerAutocomplete: (triggerChar: '@' | '/') => {
          const el = textareaRef.current;
          const cur = inputRef.current;
          const cursor = el?.selectionStart ?? cur.length;
          const before = cur.slice(0, cursor);
          const after = cur.slice(cursor);

          if (
            before.endsWith(triggerChar) &&
            (before.length === 1 || /\s/.test(before[before.length - 2]))
          ) {
            handleChange(cur, cursor);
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
      }),
      [clearDraft, closeAutocomplete, handleChange, setInput],
    );

    useEffect(() => {
      if (!activeSessionId && !activeProjectId) return;
      focusTimerRef.current = setTimeout(() => {
        focusTimerRef.current = null;
        textareaRef.current?.focus();
      }, 150);
      return () => {
        if (focusTimerRef.current !== null) {
          clearTimeout(focusTimerRef.current);
          focusTimerRef.current = null;
        }
      };
    }, [activeSessionId, activeProjectId]);

    useEffect(() => {
      return () => {
        if (compositionTimerRef.current !== null) clearTimeout(compositionTimerRef.current);
        if (focusTimerRef.current !== null) clearTimeout(focusTimerRef.current);
        if (prefillFocusRafRef.current !== null) cancelAnimationFrame(prefillFocusRafRef.current);
      };
    }, []);

    const handleKeyDown = useCallback(
      (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
        if (e.nativeEvent.isComposing || isComposingRef.current) {
          return;
        }
        if (handleAutocompleteKeydown(e)) return;
        if (handleMentionBackspace(e)) return;

        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          onSubmit();
        }
      },
      [
        handleAutocompleteKeydown,
        handleMentionBackspace,
        onSubmit,
      ],
    );

    const onChange = useCallback(
      (e: React.ChangeEvent<HTMLTextAreaElement>) => {
        const value = e.target.value;
        const cursorPos = e.target.selectionStart;
        setInput(value);
        handleChange(value, cursorPos);
      },
      [handleChange, setInput],
    );

    const onCompositionStart = useCallback(() => {
      isComposingRef.current = true;
    }, []);

    const onCompositionEnd = useCallback(() => {
      if (compositionTimerRef.current !== null) clearTimeout(compositionTimerRef.current);
      compositionTimerRef.current = setTimeout(() => {
        compositionTimerRef.current = null;
        isComposingRef.current = false;
      }, 50);
    }, []);

    // Prune both agent and workflow mentions if the user deletes their token.
    useEffect(() => {
      setSelectedAgentMentions((current) => {
        if (current.length === 0) return current;
        const retained = current.filter((mention) => input.includes(mention.token));
        return retained.length === current.length ? current : retained;
      });
      setSelectedWorkflowMentions((current) => {
        if (current.length === 0) return current;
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
      if (input.length > prevLen && !input.includes('\n') && el.scrollHeight <= el.clientHeight + 2) {
        return;
      }
      el.style.height = 'auto';
      el.style.height = Math.min(el.scrollHeight, 200) + 'px';
    }, [input]);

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
      <>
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
        <div className="chat-input-editor">
          <pre ref={overlayRef} className="highlight-overlay" aria-hidden="true">
            {highlightedTokens.map((tok, i) =>
              tok.type === 'mention' ? (
                <span key={i} className="mention-token">
                  {tok.value}
                </span>
              ) : (
                tok.value
              ),
            )}
            <br />
          </pre>
          <textarea
            ref={textareaRef}
            className="chat-input"
            value={input}
            onChange={onChange}
            onKeyDown={handleKeyDown}
            onPaste={onPaste}
            onCompositionStart={onCompositionStart}
            onCompositionEnd={onCompositionEnd}
            onScroll={handleScroll}
            autoFocus={!disabled}
            placeholder={
              disabled
                ? disabledMessage || 'Chat is disabled'
                : isProcessing
                  ? t('chat.composer.queuePlaceholder', {
                      defaultValue: 'Queue a follow-up message... (⏎ to queue)',
                    })
                  : 'Ask the agent...  Type @ for files, / for commands'
            }
            rows={1}
            disabled={disabled}
          />
        </div>
      </>
    );
  }),
);

// ── Isolated footer (git branch picker + stats) ─────────────────────────

const SteerQueuePopover = memo(function SteerQueuePopover() {
  const steerQueue = useSelector(
    (state: RootState) => state.chat.steerQueue[state.project.activeSessionId ?? ''],
  );
  if (!steerQueue) return null;
  const pending = steerQueue.filter((s) => s.status === 'pending');
  if (pending.length === 0) return null;
  return (
    <div className="steer-queue-preview">
      {pending.map((s) => (
        <div key={s.steerId} className="steer-queue-item">
          <span className="steer-queue-item-text">{s.text}</span>
        </div>
      ))}
    </div>
  );
});

const ComposerFooter = memo(function ComposerFooter({
  activeProjectId,
  effectiveWorkspacePath,
  isProcessing,
}: {
  activeProjectId: string | null;
  effectiveWorkspacePath?: string;
  isProcessing: boolean;
}) {
  const dispatch = useAppDispatch();
  const workspaceMode = useSelector(
    (state: RootState) => selectActiveSessionMeta(state)?.workspace_mode,
  );
  const sessionCwd = useSelector((state: RootState) => selectActiveSessionMeta(state)?.cwd);
  const isolationKind = useSelector(
    (state: RootState) => selectActiveSessionMeta(state)?.isolation_kind,
  );
  const worktreeBranch = useSelector(
    (state: RootState) => selectActiveSessionMeta(state)?.worktree_branch,
  );
  const isIsolatedSession = workspaceMode === 'isolated';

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

  return (
    <div className="input-footer">
      <div style={{ display: 'flex', alignItems: 'center', gap: '12px' }}>
        {isIsolatedSession && (
          <button
            type="button"
            className="isolated-workspace-pill"
            onClick={() => dispatch(openRightSidebar({ tab: 'review' }))}
            title={sessionCwd || undefined}
          >
            {isolationKind === 'git_worktree' ? (
              <GitBranchIcon size={10} />
            ) : (
              <LayersIcon size={10} />
            )}
            <span>
              {isolationKind === 'git_worktree'
                ? `Worktree · ${worktreeBranch || 'isolated'}`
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
                    <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      {branch}
                    </span>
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
  );
});

// ── Main ChatInput shell ────────────────────────────────────────────────

export const ChatInput = memo(function ChatInput({
  isProcessing,
  onSend,
  onQueueMessage,
  onSendQueuedNow,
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
  onQueueMessage?: (payload: SendPayload) => void;
  onSendQueuedNow?: (queuedId: string) => void;
  onAbort: () => void;
  currentModel: string;
  onSteer?: (message: string) => void;
  onBtwQuery?: (question: string) => void;
  disabled?: boolean;
  disabledMessage?: string;
  pendingSteerCount?: number;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const editorRef = useRef<ComposerEditorHandle>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [hasInputText, setHasInputText] = useState(false);
  const [showSteerQueue, setShowSteerQueue] = useState(false);
  const [pendingImages, setPendingImages] = useState<PendingImage[]>([]);
  const [lightboxSrc, setLightboxSrc] = useState<string | null>(null);

  const activeProjectId = useSelector((state: RootState) => state.project.activeProjectId);
  const activeSessionId = useSelector((state: RootState) => state.project.activeSessionId);
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.path : undefined;
  });
  const activeSessionCwd = useSelector((state: RootState) => selectActiveSessionMeta(state)?.cwd);
  const effectiveWorkspacePath = activeSessionCwd || activeProjectPath;

  const supportsImages = useSelector((state: RootState) => {
    const config = state.settings.config;
    const slash = currentModel.indexOf('/');
    if (slash >= 0 && config) {
      const provider = config.providers[currentModel.slice(0, slash)];
      const entry = provider?.models[currentModel.slice(slash + 1)];
      if (entry) {
        return resolveSupportsImages(entry.model_id, entry.supports_images);
      }
    }
    return resolveSupportsImages(currentModel);
  });

  const pendingImagesRef = useRef<PendingImage[]>(pendingImages);
  pendingImagesRef.current = pendingImages;

  useEffect(() => {
    return () => revokePendingImages(pendingImagesRef.current);
  }, []);

  const handleSend = useCallback(() => {
    const rawText = editorRef.current?.getText() ?? '';
    const trimmed = rawText.trim();
    const images = pendingImagesRef.current;
    if (!trimmed && images.length === 0) return;

    if (trimmed === '/btw' || trimmed.startsWith('/btw ')) {
      const question = trimmed === '/btw' ? '' : trimmed.slice(5).trim();
      if (question) {
        editorRef.current?.clearAfterSubmit();
        onBtwQuery?.(question);
      }
      return;
    }

    const agentMentions = resolveAgentMentions(
      rawText,
      editorRef.current?.getSelectedAgentMentions() ?? [],
      store.getState().agents.agents,
    );
    const workflowMentions = resolveWorkflowMentions(
      rawText,
      editorRef.current?.getSelectedWorkflowMentions() ?? [],
    );
    const payload: SendPayload = {
      text: trimmed,
      images: images.length ? images : undefined,
      agentMentions: agentMentions.length ? agentMentions : undefined,
      workflowMentions: workflowMentions.length ? workflowMentions : undefined,
    };

    // Detach image refs synchronously before clearing so unmount cleanup never
    // revokes blob URLs whose ownership just transferred to the queued/sent message.
    pendingImagesRef.current = [];
    setPendingImages([]);
    editorRef.current?.clearAfterSubmit();

    if (isProcessing) {
      if (onQueueMessage) {
        onQueueMessage(payload);
      } else {
        const sid = store.getState().project.activeSessionId;
        if (sid) {
          dispatch(
            messageQueued({
              sessionId: sid,
              text: payload.text,
              images: payload.images,
              agentMentions: payload.agentMentions,
              workflowMentions: payload.workflowMentions,
            }),
          );
        }
      }
      return;
    }

    onSend(payload);
  }, [dispatch, store, isProcessing, onQueueMessage, onSend, onBtwQuery]);

  const handleFallbackSendQueuedNow = useCallback(
    (queuedId: string) => {
      if (onSendQueuedNow) {
        onSendQueuedNow(queuedId);
        return;
      }
      const state = store.getState();
      const sid = state.project.activeSessionId;
      if (!sid) return;
      const item = state.chat.queuedMessages?.[sid]?.find((m) => m.id === queuedId);
      if (!item) return;
      dispatch(queuedMessageRemoved({ sessionId: sid, id: queuedId, keepBlobUrls: true }));
      if (isProcessing && onSteer && item.text.trim() && !item.images?.length) {
        onSteer(item.text.trim());
      } else {
        onSend({
          text: item.text,
          images: item.images,
          agentMentions: item.agentMentions,
          workflowMentions: item.workflowMentions,
        });
      }
    },
    [dispatch, isProcessing, onSend, onSendQueuedNow, onSteer, store],
  );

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

  const handlePaste = useCallback(
    async (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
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
    },
    [addImageFiles],
  );

  const handleFilePick = useCallback(
    async (e: React.ChangeEvent<HTMLInputElement>) => {
      const files = e.target.files;
      if (files?.length) await addImageFiles(files);
      e.target.value = '';
    },
    [addImageFiles],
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

  const handlePickContextFiles = useCallback(() => {
    void (async () => {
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
        editorRef.current?.insertTokens(tokens);
      } catch {
        fileInputRef.current?.click();
      }
    })();
  }, [effectiveWorkspacePath, formatPickedContextPath]);

  const handlePickImages = useCallback(() => {
    fileInputRef.current?.click();
  }, []);

  const handlePickContextFolder = useCallback(() => {
    void (async () => {
      try {
        const selected = await openDialog({
          multiple: false,
          directory: true,
          defaultPath: effectiveWorkspacePath || undefined,
        });
        if (!selected || typeof selected !== 'string') return;
        editorRef.current?.insertTokens([formatPickedContextPath(selected, true)]);
      } catch {
        // Ignore when dialog plugin is unavailable outside Tauri
      }
    })();
  }, [effectiveWorkspacePath, formatPickedContextPath]);

  const handleInsertMention = useCallback(() => {
    editorRef.current?.triggerAutocomplete('@');
  }, []);

  const handleInsertAction = useCallback(() => {
    editorRef.current?.triggerAutocomplete('/');
  }, []);

  const removePendingImage = useCallback((id: string) => {
    setPendingImages((prev) => {
      const target = prev.find((img) => img.id === id);
      if (target) revokePendingImages([target]);
      return prev.filter((img) => img.id !== id);
    });
  }, []);

  const handleTodoSend = useCallback(
    (payload: SendPayload | string) =>
      typeof payload === 'string' ? onSend({ text: payload }) : onSend(payload),
    [onSend],
  );

  const handleCloseLightbox = useCallback(() => setLightboxSrc(null), []);

  return (
    <div className="input-area">
      <TodoPanel onSend={handleTodoSend} isProcessing={isProcessing} />
      <GoalBanner />
      <QueuedMessagesTray
        isProcessing={isProcessing}
        disabled={disabled}
        onSendQueuedNow={handleFallbackSendQueuedNow}
      />
      <ImageLightbox src={lightboxSrc} onClose={handleCloseLightbox} />
      <div className="input-container" style={{ position: 'relative' }}>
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
        <ComposerEditor
          ref={editorRef}
          activeSessionId={activeSessionId}
          activeProjectId={activeProjectId}
          effectiveWorkspacePath={effectiveWorkspacePath}
          isProcessing={isProcessing}
          disabled={disabled}
          disabledMessage={disabledMessage}
          onHasTextChange={setHasInputText}
          onSubmit={handleSend}
          onPaste={handlePaste}
        />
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
                onPickFiles={handlePickContextFiles}
                onPickImages={handlePickImages}
                onPickFolder={handlePickContextFolder}
                onInsertMention={handleInsertMention}
                onInsertAction={handleInsertAction}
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
                  {showSteerQueue && pendingSteerCount > 0 && <SteerQueuePopover />}
                  {(hasInputText || pendingImages.length > 0) && (
                    <button
                      type="button"
                      className="send-btn queue-send-btn"
                      onClick={handleSend}
                      aria-label={t('chat.composer.queueButtonAria', {
                        defaultValue: 'Queue message — sends after current reply',
                      })}
                    >
                      <ArrowRightIcon size={15} aria-hidden="true" />
                    </button>
                  )}
                  <button
                    type="button"
                    className="send-btn stop-btn"
                    onClick={onAbort}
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
                  disabled={!hasInputText && pendingImages.length === 0}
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
        <ComposerFooter
          activeProjectId={activeProjectId}
          effectiveWorkspacePath={effectiveWorkspacePath}
          isProcessing={isProcessing}
        />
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
