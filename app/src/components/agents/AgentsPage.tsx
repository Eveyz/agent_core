import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useAppDispatch, useAppSelector } from "../../hooks/useAppDispatch";
import { fetchAgents, setSelectedAgent, setSelectedChannel } from "../../features/agents/agentSlice";
import type { AgentConversationView } from "../../features/agents/types";
import { AgentDashboard } from "./AgentDashboard";
import { AgentConversationChat } from "./AgentConversationChat";
import { NewAgentModal } from "../ui/NewAgentModal";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import MessageSquareIcon from "lucide-react/dist/esm/icons/message-square.mjs";
import SettingsIcon from "lucide-react/dist/esm/icons/settings.mjs";
import "./AgentsPage.css";

export function AgentsPage() {
  const dispatch = useAppDispatch();
  const selectedAgentId = useAppSelector((s) => s.agents.selectedAgentId);
  const selectedChannelId = useAppSelector((s) => s.agents.selectedChannelId);
  const agents = useAppSelector((s) => s.agents.agents);
  const activeProjectId = useAppSelector((s) => s.project.activeProjectId);
  const [newAgentOpen, setNewAgentOpen] = useState(false);

  useEffect(() => {
    dispatch(fetchAgents());
  }, [dispatch]);

  const selectedAgent = agents.find((a) => a.id === selectedAgentId);
  const channelLead = selectedChannelId
    ? agents.find((a) => a.id === selectedAgentId)
    : undefined;

  const openLatestDirect = useCallback(
    async (agentId: string) => {
      const view = await invoke<AgentConversationView>("open_agent_conversation", {
        agentId,
        projectId: activeProjectId ?? "__adhoc_chat__",
      });
      dispatch(setSelectedAgent(agentId));
      dispatch(setSelectedChannel(view.conversation.id));
      window.dispatchEvent(new Event("agent-conversations-changed"));
    },
    [activeProjectId, dispatch],
  );

  const openSettings = useCallback(
    (agentId: string) => {
      dispatch(setSelectedChannel(null));
      dispatch(setSelectedAgent(agentId));
    },
    [dispatch],
  );

  return (
    <div className="agents-page-container">
      <div className="agents-main">
        {selectedChannelId && channelLead ? (
          <AgentConversationChat
            key={selectedChannelId}
            agent={channelLead}
            channelId={selectedChannelId}
            onOpenAgentSettings={() => openSettings(channelLead.id)}
          />
        ) : selectedAgent ? (
          <AgentDashboard
            agent={selectedAgent}
            onBackToChat={() => void openLatestDirect(selectedAgent.id)}
          />
        ) : (
          <div className="agent-swarm-home">
            <div className="agent-swarm-home-hero">
              <div className="agent-swarm-home-mark">
                <BotIcon size={25} />
              </div>
              <span className="agent-swarm-home-eyebrow">Agent Directory</span>
              <h1>Meet your AI team.</h1>
              <p>
                Create and configure custom AI personas with specialized skills and memory.
                Click an agent to open its Direct chat, or create a Channel to collaborate with several agents together.
              </p>
              <button className="agent-swarm-create" onClick={() => setNewAgentOpen(true)}>
                <PlusIcon size={15} /> Create agent
              </button>
            </div>

            {agents.length > 0 ? (
              <div className="agent-swarm-contact-grid">
                {agents.map((agent) => (
                  <div
                    key={agent.id}
                    className="agent-swarm-contact-card"
                    style={{ "--agent-color": agent.color || "var(--accent)" } as React.CSSProperties}
                  >
                    <button
                      className="agent-directory-open"
                      onClick={() => openSettings(agent.id)}
                    >
                      <span className="agent-swarm-contact-avatar">
                        <BotIcon size={20} />
                        <span />
                      </span>
                      <span className="agent-swarm-contact-details">
                        <strong>{agent.name}</strong>
                        <small>{agent.description || "Custom agent"}</small>
                      </span>
                    </button>
                    <span className="agent-directory-card-actions">
                      <button
                        type="button"
                        onClick={() => openSettings(agent.id)}
                        title="Settings"
                      >
                        <SettingsIcon size={14} />
                      </button>
                      <button
                        type="button"
                        onClick={() => void openLatestDirect(agent.id)}
                      >
                        <MessageSquareIcon size={14} /> Chat
                      </button>
                    </span>
                  </div>
                ))}
              </div>
            ) : (
              <div className="agent-swarm-home-empty">Create your first agent to start chatting.</div>
            )}

            <NewAgentModal
              isOpen={newAgentOpen}
              onClose={() => setNewAgentOpen(false)}
              editingAgent={null}
              onSaved={(agent) => {
                dispatch(fetchAgents());
                if (agent) void openLatestDirect(agent.id);
              }}
            />
          </div>
        )}
      </div>
    </div>
  );
}
