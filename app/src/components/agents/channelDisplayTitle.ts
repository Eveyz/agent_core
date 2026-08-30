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
