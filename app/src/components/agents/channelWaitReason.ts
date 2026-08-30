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
