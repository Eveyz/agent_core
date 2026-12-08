import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useAppDispatch, useAppSelector } from "../../hooks/useAppDispatch";
import { fetchAgents, setSelectedAgent, setSelectedChannel } from "../../features/agents/agentSlice";
import type { AgentConversationView, ChannelListPage } from "../../features/agents/types";
import { AgentDashboard } from "./AgentDashboard";
import { AgentConversationChat } from "./AgentConversationChat";
import { NewAgentModal } from "../ui/NewAgentModal";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import "./AgentsPage.css";

export function AgentsPage() {
  const dispatch = useAppDispatch();
  const selectedAgentId = useAppSelector((s) => s.agents.selectedAgentId);
  const selectedChannelId = useAppSelector((s) => s.agents.selectedChannelId);
  const agents = useAppSelector((s) => s.agents.agents);
  const activeProjectId = useAppSelector((s) => s.project.activeProjectId);
  const [newAgentOpen, setNewAgentOpen] = useState(false);
  const [resolvingDefault, setResolvingDefault] = useState(false);
  const autoOpenedForProject = useRef<string | null>(null);

  useEffect(() => {
    dispatch(fetchAgents());
  }, [dispatch]);

  const selectedAgent = agents.find((a) => a.id === selectedAgentId);
  const channelLead = selectedChannelId
    ? agents.find((a) => a.id === selectedAgentId) ?? agents[0]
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

  const channelLeadId = channelLead?.id;
  const handleOpenChannelLeadSettings = useCallback(() => {
    if (channelLeadId) openSettings(channelLeadId);
  }, [channelLeadId, openSettings]);

  const selectedAgentIdForBack = selectedAgent?.id;
  const handleBackToChat = useCallback(() => {
    if (selectedAgentIdForBack) void openLatestDirect(selectedAgentIdForBack);
  }, [openLatestDirect, selectedAgentIdForBack]);

  // Slack-style: when landing on the Agents surface with nothing selected,
  // jump straight into the most recent channel or first agent instead of an
  // intermediate directory screen.
  useEffect(() => {
    if (selectedChannelId || selectedAgent || agents.length === 0) return;
    const scope = activeProjectId ?? "__adhoc_chat__";
    if (autoOpenedForProject.current === scope) return;
    autoOpenedForProject.current = scope;
    let cancelled = false;
    setResolvingDefault(true);
    void (async () => {
      try {
        const page = await invoke<ChannelListPage>("list_channels", { projectId: scope });
        if (cancelled) return;
        const recent = page.items[0];
        if (recent) {
          dispatch(setSelectedAgent(recent.lead_agent_id));
          dispatch(setSelectedChannel(recent.channel_id));
          return;
        }
        await openLatestDirect(agents[0].id);
      } catch {
        if (!cancelled) {
          try {
            await openLatestDirect(agents[0].id);
          } catch {
            // Leave quiet fallback below.
          }
        }
      } finally {
        if (!cancelled) setResolvingDefault(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [activeProjectId, agents, dispatch, openLatestDirect, selectedAgent, selectedChannelId]);

  return (
    <div className="agents-page-container">
      <div className="agents-main">
        {selectedChannelId && channelLead ? (
          <AgentConversationChat
            key={selectedChannelId}
            agent={channelLead}
            channelId={selectedChannelId}
            onOpenAgentSettings={handleOpenChannelLeadSettings}
          />
        ) : selectedAgent ? (
          <AgentDashboard
            agent={selectedAgent}
            onBackToChat={handleBackToChat}
          />
        ) : resolvingDefault ? (
          <div className="agents-quiet-fallback" />
        ) : (
          <div className="agents-quiet-fallback">
            <div className="agents-quiet-card">
              <h1>No agents yet</h1>
              <p>
                Create an agent from the sidebar or start below. Once created, you can chat 1:1 or group multiple agents into a channel.
              </p>
              <button
                type="button"
                className="agents-quiet-create"
                onClick={() => setNewAgentOpen(true)}
              >
                <PlusIcon size={14} aria-hidden="true" /> New agent
              </button>
            </div>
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
