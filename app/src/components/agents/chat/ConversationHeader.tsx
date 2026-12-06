import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";

export interface ConversationHeaderProps {
  title: string;
  status: string;
  meta: string;
  agentIsWorking: boolean;
  waitLabel?: string | null;
  agentName: string;
  memberCount: number;
  hasChannel: boolean;
  onOpenSettings: () => void;
}

export function ConversationHeader({
  title,
  status,
  meta,
  agentIsWorking,
  waitLabel,
  agentName,
  memberCount,
  hasChannel,
  onOpenSettings,
}: ConversationHeaderProps) {
  return (
    <header className="agent-conversation-header">
      <div className="agent-conversation-identity">
        <span className={`agent-conversation-avatar${agentIsWorking ? " working" : ""}`}>
          <BotIcon size={18} />
          <span className={`agent-presence-dot${agentIsWorking ? " working" : ""}`} />
        </span>
        <span>
          <strong>{title}</strong>
          <small>
            <span className={`agent-contact-status${agentIsWorking || waitLabel ? " working" : ""}`}>
              {status}
            </span>
            <span aria-hidden="true"> · </span>
            {meta}
          </small>
        </span>
      </div>
      <div className="agent-conversation-header-actions">
        <button
          className="agent-conversation-settings"
          onClick={onOpenSettings}
          title={memberCount > 1 && hasChannel ? "Channel settings" : `Configure ${agentName}`}
        >
          <SettingsIcon size={16} />
          <span>Settings</span>
        </button>
      </div>
    </header>
  );
}
