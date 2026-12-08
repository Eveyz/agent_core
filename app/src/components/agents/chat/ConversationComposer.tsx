import {
  forwardRef,
  memo,
  useCallback,
  useEffect,
  useId,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
} from "react";
import AlertTriangleIcon from "lucide-react/dist/esm/icons/alert-triangle.mjs";
import XIcon from "lucide-react/dist/esm/icons/x.mjs";
import StopCircleIcon from "lucide-react/dist/esm/icons/circle-stop.mjs";
import SendIcon from "lucide-react/dist/esm/icons/send.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import type { AgentDef } from "../../../features/agents/types";
import {
  clearSessionDraft,
  getSessionDraft,
  setSessionDraft,
} from "../../../hooks/sessionDraftStore";
import {
  insertAgentMentionToken,
  insertAllMentionToken,
  type SelectedAgentMention,
} from "../../chat/agentMentions";
import { MentionPicker, type MentionOption } from "./MentionPicker";
import { AgentMonogram } from "../AgentAvatar";

const MAX_TEXTAREA_HEIGHT_PX = 200;
const SAFARI_IME_WINDOW_MS = 50;

function supportsCssFieldSizing(): boolean {
  return (
    typeof CSS !== "undefined" &&
    typeof CSS.supports === "function" &&
    CSS.supports("field-sizing", "content")
  );
}

export interface ConversationComposerHandle {
  prefill: (text: string) => void;
  restoreText: (text: string) => void;
  focus: () => void;
}

export interface ConversationComposerProps {
  draftKey: string;
  placeholder: string;
  disabled: boolean;
  sending: boolean;
  showStop: boolean;
  queueDepth: number;
  error: string | null;
  memberIds: string[];
  agentsById: Map<string, AgentDef>;
  onClearError: () => void;
  onSubmit: (
    text: string,
    selectedMentions: SelectedAgentMention[],
    onClearDraft: () => void,
  ) => Promise<void>;
  onStop: () => void;
}

export const ConversationComposer = memo(
  forwardRef<ConversationComposerHandle, ConversationComposerProps>(
    function ConversationComposer(
      {
        draftKey,
        placeholder,
        disabled,
        sending,
        showStop,
        queueDepth,
        error,
        memberIds,
        agentsById,
        onClearError,
        onSubmit,
        onStop,
      },
      ref,
    ) {
      const textareaId = useId();
      const textareaRef = useRef<HTMLTextAreaElement>(null);
      const lastCompositionEndAtRef = useRef<number | null>(null);
      const lastHeightInputLenRef = useRef(0);
      const persistDrafts = !import.meta.env.VITEST;

      const [input, setInputState] = useState<string>(() =>
        persistDrafts ? getSessionDraft(draftKey) : "",
      );
      const [selectedMentions, setSelectedMentions] = useState<SelectedAgentMention[]>([]);
      const [mentionIndex, setMentionIndex] = useState(0);
      const [mentionDismissed, setMentionDismissed] = useState(false);

      const inputRef = useRef(input);
      inputRef.current = input;
      const selectedMentionsRef = useRef(selectedMentions);
      selectedMentionsRef.current = selectedMentions;

      const setInput = useCallback(
        (next: string | ((prev: string) => string)) => {
          setInputState((prev) => {
            const value = typeof next === "function" ? next(prev) : next;
            if (persistDrafts) {
              setSessionDraft(draftKey, value);
            }
            return value;
          });
        },
        [draftKey, persistDrafts],
      );

      // Sync draft when switching conversations/channels.
      const prevDraftKeyRef = useRef(draftKey);
      useEffect(() => {
        if (prevDraftKeyRef.current === draftKey) return;
        prevDraftKeyRef.current = draftKey;
        setInputState(persistDrafts ? getSessionDraft(draftKey) : "");
        setSelectedMentions([]);
        setMentionIndex(0);
        setMentionDismissed(false);
        lastHeightInputLenRef.current = 0;
      }, [draftKey, persistDrafts]);

      // Auto-focus composer after conversation finishes opening (never steals focus in tests).
      const prevDisabledRef = useRef(disabled);
      useEffect(() => {
        const becameEnabled = prevDisabledRef.current && !disabled;
        prevDisabledRef.current = disabled;
        if (!persistDrafts || disabled) return;
        if (becameEnabled || document.activeElement === document.body) {
          requestAnimationFrame(() => {
            textareaRef.current?.focus({ preventScroll: true });
          });
        }
      }, [disabled, draftKey, persistDrafts]);

      // Prune mention chips if the user deletes the @token from text.
      useEffect(() => {
        setSelectedMentions((current) => {
          if (current.length === 0) return current;
          const retained = current.filter((mention) => input.includes(mention.token));
          return retained.length === current.length ? current : retained;
        });
      }, [input]);

      // Progressive fallback auto-height when CSS `field-sizing: content` is unsupported.
      useEffect(() => {
        if (supportsCssFieldSizing()) return;
        const el = textareaRef.current;
        if (!el) return;
        const prevLen = lastHeightInputLenRef.current;
        lastHeightInputLenRef.current = input.length;
        if (!input) {
          if (el.style.height !== "") el.style.height = "";
          return;
        }
        if (input.length > prevLen && !input.includes("\n") && el.scrollHeight <= el.clientHeight + 2) {
          return;
        }
        el.style.height = "auto";
        el.style.height = `${Math.min(el.scrollHeight, MAX_TEXTAREA_HEIGHT_PX)}px`;
      }, [input]);

      const focusTextarea = useCallback(() => {
        requestAnimationFrame(() => {
          const el = textareaRef.current;
          if (!el) return;
          el.focus({ preventScroll: true });
          const len = el.value.length;
          try {
            el.setSelectionRange(len, len);
          } catch {
            // Ignore in non-standard environments.
          }
        });
      }, []);

      useImperativeHandle(
        ref,
        () => ({
          prefill: (text: string) => {
            setInput(text);
            setMentionDismissed(true);
            focusTextarea();
          },
          restoreText: (text: string) => {
            setInput(text);
            focusTextarea();
          },
          focus: focusTextarea,
        }),
        [focusTextarea, setInput],
      );

      const mentionQuery = useMemo(() => {
        const match = input.match(/(?:^|\s)@([^\s]*)$/u);
        return match?.[1]?.toLowerCase() ?? null;
      }, [input]);

      const memberCount = memberIds.length;

      const mentionOptions = useMemo((): MentionOption[] => {
        if (mentionQuery === null) return [];
        const selected = new Set(selectedMentions.map((mention) => mention.agent_id));
        const options: MentionOption[] = [];
        if (memberCount > 1 && "all".startsWith(mentionQuery)) {
          options.push({
            kind: "all",
            id: "all",
            name: "all",
            description: "Everyone in this channel",
          });
        }
        for (const agentId of memberIds) {
          const candidate = agentsById.get(agentId);
          if (!candidate || selected.has(candidate.id)) continue;
          if (!candidate.name.toLowerCase().replace(/\s+/g, "_").startsWith(mentionQuery)) continue;
          options.push({
            kind: "agent",
            id: candidate.id,
            agent: candidate,
            name: candidate.name,
            description: candidate.description || "Custom agent",
          });
        }
        return options;
      }, [agentsById, memberCount, memberIds, mentionQuery, selectedMentions]);

      const mentionPickerOpen = mentionOptions.length > 0 && !mentionDismissed;

      useEffect(() => {
        setMentionIndex(0);
        setMentionDismissed(false);
      }, [mentionQuery]);

      useEffect(() => {
        setMentionIndex((current) =>
          mentionOptions.length === 0 ? 0 : Math.min(current, mentionOptions.length - 1),
        );
      }, [mentionOptions.length]);

      const insertMention = useCallback(
        (option: MentionOption) => {
          if (option.kind === "all") {
            setInput((current) => insertAllMentionToken(current));
          } else {
            const token = `@${option.agent.name.trim().replace(/\s+/g, "_")}`;
            setInput((current) => insertAgentMentionToken(current, option.agent));
            setSelectedMentions((current) => {
              if (current.some((mention) => mention.agent_id === option.agent.id)) return current;
              return [
                ...current,
                {
                  agent_id: option.agent.id,
                  revision_id: option.agent.updated_at,
                  token,
                },
              ];
            });
          }
          setMentionDismissed(true);
          onClearError();
          focusTextarea();
        },
        [focusTextarea, onClearError, setInput],
      );

      const removeMention = useCallback(
        (mentioned: SelectedAgentMention) => {
          setSelectedMentions((current) =>
            current.filter((item) => item.agent_id !== mentioned.agent_id),
          );
          setInput((current) =>
            current.replace(mentioned.token, "").replace(/\s{2,}/g, " ").trimStart(),
          );
        },
        [setInput],
      );

      const clearDraftNow = useCallback(() => {
        setInputState("");
        setSelectedMentions([]);
        setMentionDismissed(false);
        if (persistDrafts) {
          clearSessionDraft(draftKey);
        }
      }, [draftKey, persistDrafts]);

      const triggerSend = useCallback(() => {
        const text = inputRef.current.trim();
        if (!text || disabled || sending) return;
        void onSubmit(text, selectedMentionsRef.current, clearDraftNow);
      }, [clearDraftNow, disabled, onSubmit, sending]);

      const handleFormSubmit = useCallback(
        (event: React.FormEvent<HTMLFormElement>) => {
          event.preventDefault();
          triggerSend();
        },
        [triggerSend],
      );

      const handleCompositionEnd = useCallback(
        (event: React.CompositionEvent<HTMLTextAreaElement>) => {
          // Track event.timeStamp (not Date.now()) for Safari/WKWebView bug 165004
          // where compositionend fires immediately before the confirming Enter keydown.
          lastCompositionEndAtRef.current = event.timeStamp;
        },
        [],
      );

      const handleKeyDown = useCallback(
        (event: React.KeyboardEvent<HTMLTextAreaElement>) => {
          if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) {
            return;
          }
          if (mentionPickerOpen) {
            if (event.key === "ArrowDown") {
              event.preventDefault();
              setMentionIndex((current) => (current + 1) % mentionOptions.length);
              return;
            }
            if (event.key === "ArrowUp") {
              event.preventDefault();
              setMentionIndex(
                (current) => (current - 1 + mentionOptions.length) % mentionOptions.length,
              );
              return;
            }
            if (event.key === "Enter" || event.key === "Tab") {
              event.preventDefault();
              const option = mentionOptions[mentionIndex];
              if (option) insertMention(option);
              return;
            }
            if (event.key === "Escape") {
              event.preventDefault();
              setMentionDismissed(true);
              return;
            }
          }
          if (event.key === "Enter" && !event.shiftKey) {
            event.preventDefault();
            if (
              lastCompositionEndAtRef.current !== null &&
              Math.abs(event.timeStamp - lastCompositionEndAtRef.current) < SAFARI_IME_WINDOW_MS
            ) {
              return;
            }
            triggerSend();
          }
        },
        [insertMention, mentionIndex, mentionOptions, mentionPickerOpen, triggerSend],
      );

      return (
        <div className="agent-conversation-composer">
          {error && (
            <div className="agent-conversation-error" role="alert">
              <AlertTriangleIcon size={13} aria-hidden="true" /> {error}
            </div>
          )}
          <form className="agent-conversation-input-wrap" onSubmit={handleFormSubmit}>
            {mentionPickerOpen && (
              <MentionPicker
                options={mentionOptions}
                selectedIndex={mentionIndex}
                onSelectIndex={setMentionIndex}
                onChoose={insertMention}
              />
            )}
            {selectedMentions.length > 0 && (
              <div className="agent-selected-mentions">
                {selectedMentions.map((mention) => {
                  const mentionedAgent = agentsById.get(mention.agent_id);
                  const label = mentionedAgent?.name || mention.token.slice(1);
                  return (
                    <span key={mention.agent_id}>
                      <AgentMonogram name={label} color={mentionedAgent?.color} size="xs" />
                      <span>{label}</span>
                      <button
                        type="button"
                        onClick={() => removeMention(mention)}
                        aria-label={`Remove ${label}`}
                      >
                        <XIcon size={11} aria-hidden="true" />
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
            <label htmlFor={textareaId} className="sr-only">
              {placeholder}
            </label>
            <textarea
              id={textareaId}
              ref={textareaRef}
              value={input}
              onChange={(event) => setInput(event.target.value)}
              onCompositionEnd={handleCompositionEnd}
              onKeyDown={handleKeyDown}
              placeholder={placeholder}
              rows={1}
              disabled={disabled}
            />
            <div className="agent-composer-footer">
              <span>
                Enter to send · Shift + Enter for new line
                {queueDepth > 0 ? ` · ${queueDepth} queued` : ""}
              </span>
              <div className="agent-composer-actions">
                {showStop && (
                  <button
                    className="agent-conversation-send stop"
                    onClick={onStop}
                    disabled={disabled}
                    aria-label="Stop run"
                    type="button"
                  >
                    <StopCircleIcon size={15} />
                  </button>
                )}
                <button
                  className="agent-conversation-send"
                  disabled={!input.trim() || disabled}
                  aria-label="Send message"
                  type="submit"
                >
                  {sending ? (
                    <LoaderIcon className="animate-spin" size={15} />
                  ) : (
                    <SendIcon size={15} />
                  )}
                </button>
              </div>
            </div>
          </form>
        </div>
      );
    },
  ),
);
