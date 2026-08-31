export type WorkTurn = {
  agent_id: string;
  status: string;
};

export function channelWorkStatus(
  turns: WorkTurn[],
  nameOf: (agentId: string) => string,
  currentSpeaker?: string,
): string | null {
  const running = turns.find((turn) => turn.status === "running");
  const queued = turns.filter((turn) => turn.status === "queued");
  if (running) {
    const waiting = queued[0];
    if (waiting) {
      return `${nameOf(running.agent_id)} · Working · ${nameOf(waiting.agent_id)} waiting`;
    }
    return `${nameOf(running.agent_id)} · Working`;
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
