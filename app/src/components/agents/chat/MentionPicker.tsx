import { memo, useEffect, useRef } from "react";
import type { AgentDef } from "../../../features/agents/types";
import { AgentMonogram, ChannelMark } from "../AgentAvatar";

export type MentionOption =
  | { kind: "all"; id: "all"; name: string; description: string }
  | { kind: "agent"; id: string; agent: AgentDef; name: string; description: string };

export interface MentionPickerProps {
  options: MentionOption[];
  selectedIndex: number;
  onSelectIndex: (index: number) => void;
  onChoose: (option: MentionOption) => void;
}

export const MentionPicker = memo(function MentionPicker({
  options,
  selectedIndex,
  onSelectIndex,
  onChoose,
}: MentionPickerProps) {
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const active = listRef.current?.querySelector<HTMLElement>('[aria-selected="true"]');
    if (active && typeof active.scrollIntoView === "function") {
      active.scrollIntoView({ block: "nearest" });
    }
  }, [selectedIndex, options.length]);

  if (options.length === 0) return null;

  return (
    <div
      ref={listRef}
      className="agent-conversation-mentions"
      role="listbox"
      aria-label="Mention"
    >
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
            <ChannelMark size="xs" />
          ) : (
            <AgentMonogram name={option.agent.name} color={option.agent.color} size="xs" />
          )}
          <span>{option.name}</span>
          <small>{option.description}</small>
        </button>
      ))}
    </div>
  );
});
