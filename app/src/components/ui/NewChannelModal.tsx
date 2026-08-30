import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import type { AgentDef, Channel } from "../../features/agents/types";

export function NewChannelModal({
  isOpen,
  onClose,
  agents,
  projectId,
  onCreated,
}: {
  isOpen: boolean;
  onClose: () => void;
  agents: AgentDef[];
  projectId: string;
  onCreated: (channel: Channel) => void;
}) {
  const [title, setTitle] = useState("");
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [leadId, setLeadId] = useState<string>("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const idempotencyKeyRef = useRef<string | null>(null);

  useEffect(() => {
    if (!isOpen) return;
    setTitle("");
    setSelectedIds([]);
    setLeadId("");
    setSaving(false);
    setError(null);
    idempotencyKeyRef.current = null;
  }, [isOpen]);

  useEffect(() => {
    if (!isOpen) return;
    const handler = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [isOpen, onClose]);

  const toggleAgent = useCallback((agentId: string) => {
    setSelectedIds((current) => {
      const next = current.includes(agentId)
        ? current.filter((id) => id !== agentId)
        : [...current, agentId];
      setLeadId((lead) => {
        if (next.length === 0) return "";
        if (lead && next.includes(lead)) return lead;
        return next[0];
      });
      return next;
    });
  }, []);

  const handleCreate = useCallback(async () => {
    if (selectedIds.length === 0) {
      setError("Select at least one agent.");
      return;
    }
    setSaving(true);
    setError(null);
    if (!idempotencyKeyRef.current) {
      idempotencyKeyRef.current = crypto.randomUUID();
    }
    try {
      const channel = await invoke<Channel>("create_agent_channel", {
        title: title.trim(),
        agentIds: selectedIds,
        leadAgentId: leadId || selectedIds[0],
        projectId,
        idempotencyKey: idempotencyKeyRef.current,
      });
      idempotencyKeyRef.current = null;
      onCreated(channel);
      onClose();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setSaving(false);
    }
  }, [leadId, onClose, onCreated, projectId, selectedIds, title]);

  if (!isOpen) return null;

  return (
    <div className="dialog-overlay" onClick={onClose}>
      <div className="dialog-content new-project-dialog" onClick={(event) => event.stopPropagation()}>
        <h3 className="dialog-title">New Channel</h3>
        <p className="dialog-message">
          Name the space and choose which agents join. Pick a lead explicitly.
          Project channels get their own git worktree; adhoc channels start blank so you can Import files.
        </p>

        <label className="new-project-label" htmlFor="new-channel-name">
          Name
        </label>
        <input
          id="new-channel-name"
          className="dialog-input"
          value={title}
          onChange={(event) => setTitle(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing) {
              event.preventDefault();
              void handleCreate();
            }
          }}
          placeholder="e.g. Auth review"
          disabled={saving}
          autoFocus
        />

        <label className="new-project-label">Agents</label>
        <div className="new-channel-agent-list">
          {agents.length === 0 && (
            <div className="new-channel-empty">Create an agent first.</div>
          )}
          {agents.map((agent) => {
            const checked = selectedIds.includes(agent.id);
            const lead = leadId === agent.id;
            return (
              <label key={agent.id} className={`new-channel-agent${checked ? " selected" : ""}`}>
                <input
                  type="checkbox"
                  checked={checked}
                  onChange={() => toggleAgent(agent.id)}
                  disabled={saving}
                />
                <span
                  className="new-channel-agent-avatar"
                  style={{ "--agent-color": agent.color || "var(--accent)" } as React.CSSProperties}
                >
                  <BotIcon size={14} />
                </span>
                <span className="new-channel-agent-copy">
                  <strong>{agent.name}</strong>
                  {lead && <small>Lead</small>}
                </span>
                {checked && !lead && (
                  <button
                    type="button"
                    className="new-channel-make-lead"
                    onClick={(event) => {
                      event.preventDefault();
                      setLeadId(agent.id);
                    }}
                  >
                    Make lead
                  </button>
                )}
              </label>
            );
          })}
        </div>

        {error && <div className="new-project-error">{error}</div>}

        <div className="dialog-actions">
          <button className="btn-cancel" onClick={onClose} disabled={saving}>
            Cancel
          </button>
          <button
            className="btn-confirm btn-allow"
            onClick={() => void handleCreate()}
            disabled={saving || selectedIds.length === 0}
          >
            {saving ? "Creating…" : "Create"}
          </button>
        </div>
      </div>
    </div>
  );
}
