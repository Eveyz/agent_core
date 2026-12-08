import { useCallback, useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import BotIcon from "lucide-react/dist/esm/icons/bot.mjs";
import FileIcon from "lucide-react/dist/esm/icons/file.mjs";
import PlusIcon from "lucide-react/dist/esm/icons/plus.mjs";
import TrashIcon from "lucide-react/dist/esm/icons/trash-2.mjs";
import type { AgentDef, Channel, ChannelArtifact } from "../../features/agents/types";
import { useConfirmDialog } from "./DialogManager";

export function ChannelSettingsModal({
  isOpen,
  channel,
  agents,
  onClose,
  onUpdated,
}: {
  isOpen: boolean;
  channel: Channel;
  agents: AgentDef[];
  onClose: () => void;
  onUpdated: (channel: Channel) => void;
}) {
  const [title, setTitle] = useState(channel.title);
  const [instructions, setInstructions] = useState(channel.instructions);
  const [collaborationMode, setCollaborationMode] = useState<"lead" | "roundtable">(
    channel.collaboration_mode === "roundtable" ? "roundtable" : "lead",
  );
  const [workspaceMode, setWorkspaceMode] = useState<"isolated" | "project">("isolated");
  const [artifacts, setArtifacts] = useState<ChannelArtifact[]>([]);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const { confirm, dialogElement } = useConfirmDialog();
  const dirty = title !== channel.title || instructions !== channel.instructions;

  useEffect(() => {
    if (!isOpen) return;
    setTitle(channel.title);
    setInstructions(channel.instructions);
    setCollaborationMode(
      channel.collaboration_mode === "roundtable" ? "roundtable" : "lead",
    );
    setSaving(false);
    setError(null);
  }, [channel.collaboration_mode, channel.instructions, channel.title, isOpen]);

  const requestClose = useCallback(async () => {
    if (dirty) {
      const discard = await confirm({
        title: "Discard changes?",
        message: "You have unsaved channel name or description changes.",
        confirmLabel: "Discard",
        cancelLabel: "Keep editing",
        danger: true,
      });
      if (!discard) return;
    }
    onClose();
  }, [confirm, dirty, onClose]);

  useEffect(() => {
    if (!isOpen) return;
    const handler = (event: KeyboardEvent) => {
      if (event.key === "Escape") void requestClose();
    };
    document.addEventListener("keydown", handler);
    return () => document.removeEventListener("keydown", handler);
  }, [isOpen, requestClose]);

  const loadArtifacts = useCallback(async () => {
    try {
      const listed = await invoke<ChannelArtifact[]>("list_channel_artifacts", {
        channelId: channel.id,
      });
      setArtifacts(listed);
    } catch (reason) {
      setArtifacts([]);
      setError(String(reason));
    }
  }, [channel.id]);

  useEffect(() => {
    if (!isOpen) return;
    void loadArtifacts();
    void invoke<string>("get_channel_workspace_mode", { channelId: channel.id })
      .then((mode) => {
        setWorkspaceMode(mode === "project" ? "project" : "isolated");
      })
      .catch(() => undefined);
  }, [channel.id, isOpen, loadArtifacts]);

  const changeCollaborationMode = useCallback(
    async (mode: "lead" | "roundtable") => {
      setError(null);
      setStatus(null);
      try {
        const updated = await invoke<Channel>("set_channel_collaboration_mode", {
          channelId: channel.id,
          mode,
        });
        setCollaborationMode(
          updated.collaboration_mode === "roundtable" ? "roundtable" : "lead",
        );
        onUpdated(updated);
        setStatus(
          mode === "roundtable"
            ? "Roundtable mode: every member shares 1 round per message, then returns control to you."
            : "Lead-managed mode: Lead responds by default and explicitly delegates via handoff_to.",
        );
      } catch (reason) {
        setError(String(reason));
      }
    },
    [channel.id, onUpdated],
  );

  const changeWorkspaceMode = useCallback(
    async (mode: "isolated" | "project") => {
      setError(null);
      setStatus(null);
      try {
        const saved = await invoke<string>("set_channel_workspace_mode", {
          channelId: channel.id,
          mode,
        });
        const resolved = saved === "project" ? "project" : "isolated";
        setWorkspaceMode(resolved);
        setStatus(
          resolved === "project"
            ? "Workspace bound directly to project directory (protected by async read/write leases)."
            : "Workspace isolated to dedicated channel scratch directory.",
        );
      } catch (reason) {
        setError(String(reason));
      }
    },
    [channel.id],
  );

  const agentsById = useMemo(
    () => new Map(agents.map((agent) => [agent.id, agent])),
    [agents],
  );
  const memberIds = channel.members.map((member) => member.agent_id);
  const available = agents.filter((agent) => !memberIds.includes(agent.id));

  const applyChannel = useCallback(
    (next: Channel) => {
      onUpdated(next);
    },
    [onUpdated],
  );

  const handleSave = useCallback(async () => {
    setSaving(true);
    setError(null);
    try {
      const next = await invoke<Channel>("update_agent_channel", {
        channelId: channel.id,
        title: title.trim(),
        instructions,
      });
      applyChannel(next);
      onClose();
    } catch (reason) {
      setError(String(reason));
    } finally {
      setSaving(false);
    }
  }, [applyChannel, channel.id, instructions, onClose, title]);

  const addMember = useCallback(
    async (agentId: string) => {
      setError(null);
      try {
        applyChannel(
          await invoke<Channel>("add_channel_member", { channelId: channel.id, agentId }),
        );
      } catch (reason) {
        setError(String(reason));
      }
    },
    [applyChannel, channel.id],
  );

  const removeMember = useCallback(
    async (agentId: string) => {
      const name = agentsById.get(agentId)?.name || agentId;
      const agreed = await confirm({
        title: `Remove ${name}?`,
        message: `${name} will leave this channel. History stays.`,
        confirmLabel: "Remove",
        cancelLabel: "Cancel",
        danger: true,
      });
      if (!agreed) return;
      setError(null);
      try {
        applyChannel(
          await invoke<Channel>("remove_channel_member", { channelId: channel.id, agentId }),
        );
      } catch (reason) {
        setError(String(reason));
      }
    },
    [agentsById, applyChannel, channel.id, confirm],
  );

  const setLead = useCallback(
    async (agentId: string) => {
      setError(null);
      try {
        applyChannel(
          await invoke<Channel>("set_channel_lead", { channelId: channel.id, agentId }),
        );
      } catch (reason) {
        setError(String(reason));
      }
    },
    [applyChannel, channel.id],
  );

  const deleteArtifact = useCallback(
    async (relativePath: string) => {
      const agreed = await confirm({
        title: "Delete file?",
        message: `Delete ${relativePath} from this channel workspace?`,
        confirmLabel: "Delete",
        cancelLabel: "Cancel",
        danger: true,
      });
      if (!agreed) return;
      setError(null);
      try {
        await invoke("delete_channel_artifact", { channelId: channel.id, relativePath });
        await loadArtifacts();
      } catch (reason) {
        setError(String(reason));
      }
    },
    [channel.id, confirm, loadArtifacts],
  );

  const importFiles = useCallback(async () => {
    const selected = await open({ multiple: true, directory: false });
    if (!selected) return;
    const paths = Array.isArray(selected) ? selected : [selected];
    setError(null);
    setStatus(null);
    try {
      const listed = await invoke<ChannelArtifact[]>("import_channel_paths", {
        channelId: channel.id,
        paths,
      });
      setArtifacts(listed);
      setStatus(`Imported ${paths.length} path(s).`);
    } catch (reason) {
      setError(String(reason));
    }
  }, [channel.id]);

  const applyBack = useCallback(async () => {
    const agreed = await confirm({
      title: "Apply back to project?",
      message: "Copy workspace changes onto the project working tree. You resolve any conflicts there.",
      confirmLabel: "Apply Back",
      cancelLabel: "Cancel",
    });
    if (!agreed) return;
    setError(null);
    setStatus(null);
    try {
      const message = await invoke<string>("apply_channel_back", { channelId: channel.id });
      setStatus(message);
    } catch (reason) {
      setError(String(reason));
    }
  }, [channel.id, confirm]);

  if (!isOpen) return null;

  return (
    <div className="dialog-overlay" onClick={() => void requestClose()}>
      <div
        className="dialog-content new-project-dialog channel-settings-dialog"
        onClick={(event) => event.stopPropagation()}
      >
        <h3 className="dialog-title">Channel settings</h3>
        <p className="dialog-message">
          Name the room, decide who is here, and manage files in this channel’s workspace.
        </p>

        <div className="channel-settings-identity">
          <div>
            <label className="new-project-label" htmlFor="channel-settings-name">
              Name
            </label>
            <input
              id="channel-settings-name"
              className="dialog-input"
              value={title}
              onChange={(event) => setTitle(event.target.value)}
              disabled={saving}
              autoFocus
            />
          </div>
          <div>
            <label className="new-project-label" htmlFor="channel-settings-about">
              Description
            </label>
            <textarea
              id="channel-settings-about"
              className="dialog-input channel-settings-about"
              value={instructions}
              onChange={(event) => setInstructions(event.target.value)}
              rows={2}
              placeholder="What this channel is for"
              disabled={saving}
            />
          </div>
        </div>

        <div className="channel-settings-people">
          <section>
            <label className="new-project-label">
              Members
              <span>{channel.members.length}</span>
            </label>
            <div className="channel-settings-people-list">
              {channel.members.map((member) => {
                const agent = agentsById.get(member.agent_id);
                const lead = member.role === "lead" || member.agent_id === channel.lead_agent_id;
                return (
                  <div key={member.agent_id} className="channel-settings-person in-channel">
                    <span
                      className="new-channel-agent-avatar"
                      style={{ "--agent-color": agent?.color || "var(--accent)" } as React.CSSProperties}
                    >
                      <BotIcon size={14} />
                    </span>
                    <span className="new-channel-agent-copy">
                      <strong>{agent?.name || member.agent_id}</strong>
                      {lead ? <small>Lead</small> : <small>{agent?.description || "Member"}</small>}
                    </span>
                    <span className="channel-settings-member-actions">
                      {!lead && (
                        <button type="button" onClick={() => void setLead(member.agent_id)}>
                          Make lead
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() => void removeMember(member.agent_id)}
                        disabled={channel.members.length <= 1}
                      >
                        Remove
                      </button>
                    </span>
                  </div>
                );
              })}
            </div>
          </section>

          <section>
            <label className="new-project-label">
              Add members
              {available.length > 0 && <span>{available.length}</span>}
            </label>
            <div className="channel-settings-people-list">
              {available.length === 0 ? (
                <div className="new-channel-empty">Everyone is already in this channel.</div>
              ) : (
                available.map((agent) => (
                  <button
                    key={agent.id}
                    type="button"
                    className="channel-settings-person add-agent"
                    onClick={() => void addMember(agent.id)}
                  >
                    <span
                      className="new-channel-agent-avatar"
                      style={{ "--agent-color": agent.color || "var(--accent)" } as React.CSSProperties}
                    >
                      <BotIcon size={14} />
                    </span>
                    <span className="new-channel-agent-copy">
                      <strong>{agent.name}</strong>
                      <small>{agent.description || "Custom agent"}</small>
                    </span>
                    <PlusIcon size={14} />
                  </button>
                ))
              )}
            </div>
          </section>
        </div>

        <div className="channel-workspace-mode">
          <label className="new-project-label" htmlFor="channel-collaboration-mode-select">
            Collaboration Mode
          </label>
          <select
            id="channel-collaboration-mode-select"
            className="dialog-input"
            value={collaborationMode}
            onChange={(event) =>
              void changeCollaborationMode(
                event.target.value === "roundtable" ? "roundtable" : "lead",
              )
            }
            disabled={saving}
          >
            <option value="lead">
              Lead-managed (Recommended) — Lead responds &amp; delegates via handoff_to
            </option>
            <option value="roundtable">
              Roundtable (1 round) — Every member speaks once per message, no auto-loops
            </option>
          </select>
        </div>

        {channel.project_id && channel.project_id !== "__adhoc_chat__" && (
          <div className="channel-workspace-mode">
            <label className="new-project-label" htmlFor="channel-workspace-mode-select">
              Execution Workspace
            </label>
            <select
              id="channel-workspace-mode-select"
              className="dialog-input"
              value={workspaceMode}
              onChange={(event) =>
                void changeWorkspaceMode(event.target.value === "project" ? "project" : "isolated")
              }
              disabled={saving}
            >
              <option value="isolated">Isolated channel sandbox (Apply Back manually)</option>
              <option value="project">Direct project directory (shared live workspace)</option>
            </select>
          </div>
        )}

        <label className="new-project-label">Artifacts</label>
        <div className="channel-artifact-actions">
          <button type="button" onClick={() => void importFiles()}>Import…</button>
          <button type="button" onClick={() => void applyBack()}>Apply Back</button>
        </div>
        <div className="channel-artifact-list">
          {artifacts.length === 0 ? (
            <div className="new-channel-empty">No files in this channel workspace yet.</div>
          ) : (
            artifacts.map((artifact) => (
              <div key={artifact.relative_path} className="channel-artifact-row">
                <FileIcon size={13} />
                <span>{artifact.relative_path}</span>
                <button
                  type="button"
                  onClick={() => void deleteArtifact(artifact.relative_path)}
                  aria-label={`Delete ${artifact.relative_path}`}
                >
                  <TrashIcon size={13} />
                </button>
              </div>
            ))
          )}
        </div>

        {status && <div className="new-project-hint">{status}</div>}
        {error && <div className="new-project-error">{error}</div>}

        <div className="dialog-actions">
          <button className="btn-cancel" onClick={() => void requestClose()} disabled={saving}>
            Close
          </button>
          <button className="btn-confirm btn-allow" onClick={() => void handleSave()} disabled={saving}>
            {saving ? "Saving…" : "Save"}
          </button>
        </div>
        {dialogElement}
      </div>
    </div>
  );
}
