import { memo } from "react";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import type { AgentDef } from "../../../features/agents/types";
import { AgentMonogram, ChannelMark } from "../AgentAvatar";

export interface ConversationHeaderProps {
  title: string;
  status: string;
  meta: string;
  agentIsWorking: boolean;
  waitLabel?: string | null;
  agentName: string;
  agentColor?: string;
  memberCount: number;
  members?: AgentDef[];
  activeSpeakerIds?: string[];
  hasChannel: boolean;
  onOpenSettings: () => void;
}

export const ConversationHeader = memo(function ConversationHeader({
  title,
  status,
  meta,
  agentIsWorking,
  waitLabel,
  agentName,
  agentColor,
  memberCount,
  members = [],
  activeSpeakerIds = [],
  hasChannel,
  onOpenSettings,
}: ConversationHeaderProps) {
  const isTeam = memberCount > 1;
  const activeSet = new Set(activeSpeakerIds);
  const visibleMembers = members.slice(0, 5);
  const extraCount = Math.max(0, members.length - visibleMembers.length);

  return (
    <header className="agent-conversation-header">
      <div className="agent-conversation-identity">
        {isTeam ? (
          <ChannelMark
            size="md"
            working={agentIsWorking}
            className={`agent-conversation-avatar${agentIsWorking ? " working" : ""}`}
          />
        ) : (
          <AgentMonogram
            name={title || agentName}
            color={agentColor}
            size="md"
            working={agentIsWorking}
            className={`agent-conversation-avatar${agentIsWorking ? " working" : ""}`}
          />
        )}
        <span className="agent-conversation-identity-text">
          <strong>{title}</strong>
          <small>
            <span className={`agent-contact-status${agentIsWorking || waitLabel ? " working" : ""}`}>
              {status}
            </span>
            <span aria-hidden="true"> · </span>
            <span className="agent-header-meta-text">{meta}</span>
          </small>
        </span>
      </div>
      <div className="agent-conversation-header-actions">
        {isTeam && visibleMembers.length > 0 && (
          <div className="agent-header-roster" aria-label="Channel members">
            {visibleMembers.map((member) => (
              <span
                key={member.id}
                className={`agent-header-roster-item${activeSet.has(member.id) ? " is-speaking" : ""}`}
                title={member.name}
              >
                <AgentMonogram
                  name={member.name}
                  color={member.color}
                  size="xs"
                  working={activeSet.has(member.id)}
                />
              </span>
            ))}
            {extraCount > 0 && (
              <span className="agent-header-roster-more">+{extraCount}</span>
            )}
          </div>
        )}
        <button
          type="button"
          className="agent-conversation-settings"
          onClick={onOpenSettings}
          title={isTeam && hasChannel ? "Channel settings" : `Configure ${agentName}`}
          aria-label={isTeam && hasChannel ? "Channel settings" : `Configure ${agentName}`}
        >
          <SettingsIcon size={14} aria-hidden="true" />
          <span>Settings</span>
        </button>
      </div>
    </header>
  );
});
