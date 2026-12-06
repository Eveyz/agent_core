import AlertTriangleIcon from "lucide-react/dist/esm/icons/alert-triangle.mjs";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import XIcon from "lucide-react/dist/esm/icons/x.mjs";
import StopCircleIcon from "lucide-react/dist/esm/icons/circle-stop.mjs";
import SendIcon from "lucide-react/dist/esm/icons/send.mjs";
import LoaderIcon from "lucide-react/dist/esm/icons/loader.mjs";
import type { AgentDef } from "../../../features/agents/types";
import type { SelectedAgentMention } from "../../chat/agentMentions";
import { MentionPicker, type MentionOption } from "./MentionPicker";

export interface ConversationComposerProps {
  input: string;
  onChangeInput: (val: string) => void;
  onKeyDown: (e: React.KeyboardEvent<HTMLTextAreaElement>) => void;
  placeholder: string;
  disabled: boolean;
  sending: boolean;
  showStop: boolean;
  queueDepth: number;
  error: string | null;
  selectedMentions: SelectedAgentMention[];
  agentsById: Map<string, AgentDef>;
  onRemoveMention: (mention: SelectedAgentMention) => void;
  mentionPickerOpen: boolean;
  mentionOptions: MentionOption[];
  mentionIndex: number;
  onSelectMentionIndex: (index: number) => void;
  onInsertMention: (option: MentionOption) => void;
  onSend: () => void;
  onStop: () => void;
}

export function ConversationComposer({
  input,
  onChangeInput,
  onKeyDown,
  placeholder,
  disabled,
  sending,
  showStop,
  queueDepth,
  error,
  selectedMentions,
  agentsById,
  onRemoveMention,
  mentionPickerOpen,
  mentionOptions,
  mentionIndex,
  onSelectMentionIndex,
  onInsertMention,
  onSend,
  onStop,
}: ConversationComposerProps) {
  return (
    <div className="agent-conversation-composer">
      {error && (
        <div className="agent-conversation-error">
          <AlertTriangleIcon size={13} /> {error}
        </div>
      )}
      <div className="agent-conversation-input-wrap">
        {mentionPickerOpen && (
          <MentionPicker
            options={mentionOptions}
            selectedIndex={mentionIndex}
            onSelectIndex={onSelectMentionIndex}
            onChoose={onInsertMention}
          />
        )}
        {selectedMentions.length > 0 && (
          <div className="agent-selected-mentions">
            {selectedMentions.map((mention) => {
              const mentionedAgent = agentsById.get(mention.agent_id);
              return (
                <span key={mention.agent_id}>
                  <BotIcon size={11} /> {mentionedAgent?.name || mention.token.slice(1)}
                  <button
                    onClick={() => onRemoveMention(mention)}
                    aria-label={`Remove ${mentionedAgent?.name || mention.token}`}
                  >
                    <XIcon size={11} />
                  </button>
                </span>
              );
            })}
          </div>
        )}
        <textarea
          value={input}
          onChange={(event) => onChangeInput(event.target.value)}
          onKeyDown={onKeyDown}
          placeholder={placeholder}
          rows={2}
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
              onClick={onSend}
              disabled={!input.trim() || disabled}
              aria-label="Send message"
              type="button"
            >
              {sending ? (
                <LoaderIcon className="animate-spin" size={15} />
              ) : (
                <SendIcon size={15} />
              )}
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
