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
