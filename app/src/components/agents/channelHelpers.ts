const UUID_RE =
  /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export function channelDisplayTitle(
  channel: {
    title?: string | null;
    is_direct?: boolean;
    lead_agent_id: string;
    channel_id?: string;
    id?: string;
    members?: Array<{ agent_id: string }>;
  },
  agentsById: Map<string, { name: string }>,
): string {
  const lead = agentsById.get(channel.lead_agent_id);
  const stored = channel.title?.trim() ?? "";
  const id = channel.channel_id ?? channel.id ?? "";
  const memberCount = channel.members?.length;
  const isDirect = channel.is_direct ?? (memberCount != null && memberCount <= 1);
  const placeholder =
    !stored || stored === id || stored === channel.lead_agent_id || UUID_RE.test(stored);
  if (isDirect || placeholder) {
    return lead?.name || (!placeholder ? stored : "") || channel.lead_agent_id;
  }
  return stored;
}

export function channelWaitLabel(
  reason?: string | null,
  pendingApprovals = 0,
): string | null {
  if (pendingApprovals > 0 || reason === "waiting_approval") {
    return "Waiting for approval";
  }
  if (reason === "waiting_workspace") return "Waiting for workspace";
  if (reason === "queued_behind_run" || reason === "queued") {
    return "Queued behind channel run";
  }
  if (reason === "waiting_input") return "Waiting for input";
  if (reason === "waiting_agent" || reason === "waiting_for_agent") {
    return "Waiting for agent";
  }
  if (reason === "run_failed") return "Run interrupted";
  return null;
}

export type WorkTurn = {
  agent_id: string;
  status: string;
};

export function channelWorkStatus(
  turns: WorkTurn[],
  nameOf: (agentId: string) => string,
  currentSpeaker?: string,
): string | null {
  const runningList = turns.filter((turn) => turn.status === "running");
  const queued = turns.filter((turn) => turn.status === "queued");
  if (runningList.length > 0) {
    const activeNames = runningList.map((turn) => nameOf(turn.agent_id)).join(", ");
    const waiting = queued[0];
    if (waiting) {
      return `${activeNames} · Working · ${nameOf(waiting.agent_id)} waiting`;
    }
    return `${activeNames} · Working`;
  }
  const previous = [...turns]
    .reverse()
    .find((turn) => turn.status === "completed" || turn.status === "passed");
  if (queued[0] && previous) {
    return `${nameOf(queued[0].agent_id)} · Waiting for ${nameOf(previous.agent_id)}`;
  }
  if (currentSpeaker) {
    return `${nameOf(currentSpeaker)} · Working`;
  }
  return null;
}
