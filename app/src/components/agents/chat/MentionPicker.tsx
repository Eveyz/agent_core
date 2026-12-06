import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import UsersIcon from "lucide-react/dist/esm/icons/users.mjs";
import type { AgentDef } from "../../../features/agents/types";

export type MentionOption =
  | { kind: "all"; id: "all"; name: string; description: string }
  | { kind: "agent"; id: string; agent: AgentDef; name: string; description: string };

export interface MentionPickerProps {
  options: MentionOption[];
  selectedIndex: number;
  onSelectIndex: (index: number) => void;
  onChoose: (option: MentionOption) => void;
}

export function MentionPicker({
  options,
  selectedIndex,
  onSelectIndex,
  onChoose,
}: MentionPickerProps) {
  if (options.length === 0) return null;

  return (
    <div className="agent-conversation-mentions" role="listbox" aria-label="Mention">
      <div className="agent-mentions-heading">Mention</div>
      {options.map((option, index) => (
        <button
          key={option.id}
          type="button"
          role="option"
          aria-selected={index === selectedIndex}
          className={index === selectedIndex ? "selected" : undefined}
          onMouseEnter={() => onSelectIndex(index)}
          onClick={() => onChoose(option)}
        >
          {option.kind === "all" ? (
            <span className="agent-mention-avatar">
              <UsersIcon size={13} />
            </span>
          ) : (
            <span
              className="agent-mention-avatar"
              style={{ "--mention-color": option.agent.color || "var(--accent)" } as React.CSSProperties}
            >
              <BotIcon size={13} />
            </span>
          )}
          <span>{option.name}</span>
          <small>{option.description}</small>
        </button>
      ))}
    </div>
  );
}
