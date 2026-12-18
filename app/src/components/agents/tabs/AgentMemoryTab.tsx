import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { AgentDef } from "../../../features/agents/types";
import { useAppDispatch, useAppSelector } from "../../../hooks/useAppDispatch";
import { searchAgentMemory } from "../../../features/agents/agentSlice";
import SearchIcon from "lucide-react/dist/esm/icons/search.mjs";
import BrainIcon from "lucide-react/dist/esm/icons/brain.mjs";
import SparklesIcon from "lucide-react/dist/esm/icons/sparkles.mjs";
import RotateCcwIcon from "lucide-react/dist/esm/icons/rotate-ccw.mjs";
import TrashIcon from "lucide-react/dist/esm/icons/trash-2.mjs";
import SaveIcon from "lucide-react/dist/esm/icons/save.mjs";
import GlobeIcon from "lucide-react/dist/esm/icons/globe.mjs";

interface AgentPersonaMemoryView {
  agent_id: string;
  path: string;
  content: string;
  char_count: number;
  budget_chars: number;
  has_backup: boolean;
  global_profile_preview: string;
  global_profile_chars: number;
}

interface AgentMemoryTabProps {
  agent: AgentDef;
}

const NOTEBOOK_PLACEHOLDER = `## Role Standards & Rules
- Add durable standards, metrics, or checklists for this agent.

## Domain Notes & Findings
- Durable facts and conclusions from past tasks.

## Lessons & Pitfalls
- Mistakes to avoid or verification steps that matter.

## Working Style
- Output structure and communication preferences for this role.`;

const EMPTY_MEMORIES: import("../../../features/agents/types").AgentMemoryRecord[] = [];

export function AgentMemoryTab({ agent }: AgentMemoryTabProps) {
  const dispatch = useAppDispatch();
  const memories = useAppSelector((s) => s.agents.memoriesByAgent[agent.id] ?? EMPTY_MEMORIES);
  const [searchQuery, setSearchQuery] = useState("");

  const [view, setView] = useState<AgentPersonaMemoryView | null>(null);
  const [draft, setDraft] = useState("");
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [reorganizing, setReorganizing] = useState(false);
  const [showGlobalPreview, setShowGlobalPreview] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadPersonaMemory = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const data = await invoke<AgentPersonaMemoryView>("get_agent_persona_memory", {
        agentId: agent.id,
      });
      setView(data);
      setDraft(data.content);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setLoading(false);
    }
  }, [agent.id]);

  useEffect(() => {
    setNotice(null);
    void loadPersonaMemory();
    dispatch(searchAgentMemory({ agentId: agent.id, query: "" }));
  }, [agent.id, dispatch, loadPersonaMemory]);

  const dirty = view !== null && draft !== view.content;
  const liveCharCount = draft.length;
  const budgetChars = view?.budget_chars ?? 3000;
  const budgetPct = Math.min(100, Math.round((liveCharCount / Math.max(1, budgetChars)) * 100));
  const overBudget = liveCharCount > budgetChars;

  const handleSave = async () => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const updated = await invoke<AgentPersonaMemoryView>("save_agent_persona_memory", {
        agentId: agent.id,
        content: draft,
      });
      setView(updated);
      setDraft(updated.content);
      setNotice("Saved persona notebook.");
    } catch (reason) {
      setError(String(reason));
    } finally {
      setSaving(false);
    }
  };

  const handleReorganize = async () => {
    setReorganizing(true);
    setError(null);
    setNotice(null);
    try {
      if (dirty) {
        await invoke("save_agent_persona_memory", {
          agentId: agent.id,
          content: draft,
        });
      }
      const res = await invoke<{
        view: AgentPersonaMemoryView;
        before_chars: number;
        after_chars: number;
      }>("reorganize_agent_persona_memory", { agentId: agent.id });
      setView(res.view);
      setDraft(res.view.content);
      setNotice(
        `Reorganized (${res.before_chars} → ${res.after_chars} chars). Previous version backed up.`,
      );
    } catch (reason) {
      setError(String(reason));
    } finally {
      setReorganizing(false);
    }
  };

  const handleRestoreBackup = async () => {
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const restored = await invoke<AgentPersonaMemoryView>(
        "restore_agent_persona_memory_backup",
        { agentId: agent.id },
      );
      setView(restored);
      setDraft(restored.content);
      setNotice("Restored previous backup.");
    } catch (reason) {
      setError(String(reason));
    } finally {
      setSaving(false);
    }
  };

  const handleSearch = (e: React.FormEvent) => {
    e.preventDefault();
    dispatch(searchAgentMemory({ agentId: agent.id, query: searchQuery }));
  };

  const handleDeleteLegacy = async (entryId: string) => {
    try {
      await invoke("delete_agent_memory_entry", { entryId });
      dispatch(searchAgentMemory({ agentId: agent.id, query: searchQuery }));
    } catch (reason) {
      setError(String(reason));
    }
  };

  const handleClearLegacy = async () => {
    try {
      const removed = await invoke<number>("clear_agent_legacy_memories", {
        agentId: agent.id,
      });
      dispatch(searchAgentMemory({ agentId: agent.id, query: "" }));
      setNotice(`Cleared ${removed} archived memory record(s).`);
    } catch (reason) {
      setError(String(reason));
    }
  };

  return (
    <div className="agent-memory-tab" style={{ display: "flex", gap: "28px", height: "100%" }}>
      {/* Left: Curated Per-Agent Persona Memory (memory.md) */}
      <div style={{ flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: "12px" }}>
        <div
          style={{
            display: "flex",
            alignItems: "center",
            justifyContent: "space-between",
            gap: "12px",
            flexWrap: "wrap",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            <BrainIcon size={18} color="var(--accent)" aria-hidden="true" />
            <div>
              <h3 style={{ fontSize: "15px", fontWeight: 600, margin: 0, color: "var(--text-main)" }}>
                {agent.name} Persona Notebook (memory.md)
              </h3>
              <div style={{ fontSize: "11px", color: "var(--text-tertiary)", marginTop: "2px" }}>
                {agent.memory_enabled > 0
                  ? `Injected every turn · Agent can update via save_agent_note${view?.path ? ` · ${view.path}` : ""}`
                  : "Persona memory is currently disabled in Configuration."}
              </div>
            </div>
          </div>

          <div style={{ display: "flex", alignItems: "center", gap: "8px" }}>
            {view?.has_backup && (
              <button
                type="button"
                className="btn-secondary"
                onClick={() => void handleRestoreBackup()}
                disabled={saving || reorganizing}
                style={{ display: "inline-flex", alignItems: "center", gap: "5px", fontSize: "12px", padding: "5px 10px" }}
              >
                <RotateCcwIcon size={12} aria-hidden="true" />
                Restore
              </button>
            )}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => void handleReorganize()}
              disabled={saving || reorganizing || !draft.trim()}
              style={{ display: "inline-flex", alignItems: "center", gap: "5px", fontSize: "12px", padding: "5px 10px" }}
            >
              <SparklesIcon size={12} aria-hidden="true" />
              {reorganizing ? "Organizing…" : "AI Organize"}
            </button>
            <button
              type="button"
              className="btn-primary"
              onClick={() => void handleSave()}
              disabled={saving || reorganizing || !dirty}
              style={{ display: "inline-flex", alignItems: "center", gap: "5px", fontSize: "12px", padding: "5px 12px" }}
            >
              <SaveIcon size={12} aria-hidden="true" />
              {saving ? "Saving…" : "Save"}
            </button>
          </div>
        </div>

        {/* Shared Global User Profile Banner */}
        <div
          style={{
            border: "1px solid var(--border-default)",
            borderRadius: "8px",
            padding: "8px 12px",
            background: "var(--overlay-0_02)",
            fontSize: "12px",
          }}
        >
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
            <span style={{ display: "inline-flex", alignItems: "center", gap: "6px", color: "var(--text-secondary)" }}>
              <GlobeIcon size={13} color="var(--accent)" aria-hidden="true" />
              Shared Global User Profile (<code>agverse.md</code>):{" "}
              {view && view.global_profile_chars > 0
                ? `${view.global_profile_chars} chars inherited read-only`
                : "empty"}
            </span>
            {view && view.global_profile_chars > 0 && (
              <button
                type="button"
                onClick={() => setShowGlobalPreview((v) => !v)}
                style={{
                  border: 0,
                  background: "transparent",
                  color: "var(--accent)",
                  fontSize: "11.5px",
                  cursor: "pointer",
                  padding: "2px 4px",
                }}
              >
                {showGlobalPreview ? "Hide" : "Preview"}
              </button>
            )}
          </div>
          {showGlobalPreview && view?.global_profile_preview && (
            <pre
              style={{
                margin: "8px 0 0",
                padding: "8px 10px",
                borderRadius: "6px",
                background: "var(--bg-main)",
                border: "1px solid var(--border-subtle)",
                fontSize: "11.5px",
                color: "var(--text-secondary)",
                fontFamily: "var(--font-mono)",
                whiteSpace: "pre-wrap",
                maxHeight: "140px",
                overflowY: "auto",
              }}
            >
              {view.global_profile_preview}
            </pre>
          )}
        </div>

        {/* Budget meter */}
        <div style={{ display: "flex", alignItems: "center", gap: "10px", fontSize: "11.5px", color: overBudget ? "var(--warning)" : "var(--text-tertiary)" }}>
          <div style={{ flex: 1, height: "4px", borderRadius: "999px", background: "var(--overlay-0_08)", overflow: "hidden" }}>
            <div
              style={{
                width: `${budgetPct}%`,
                height: "100%",
                background: overBudget ? "var(--warning)" : "var(--accent)",
                transition: "width 0.15s ease",
              }}
            />
          </div>
          <span style={{ fontVariantNumeric: "tabular-nums" }}>
            {liveCharCount} / {budgetChars} chars
          </span>
        </div>

        <label htmlFor="agent-persona-memory-editor" className="sr-only">
          Persona memory markdown editor
        </label>
        <textarea
          id="agent-persona-memory-editor"
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          disabled={loading || saving || reorganizing}
          placeholder={NOTEBOOK_PLACEHOLDER}
          spellCheck={false}
          style={{
            flex: 1,
            width: "100%",
            minHeight: "240px",
            resize: "none",
            background: "var(--overlay-0_02)",
            border: "1px solid var(--overlay-0_08)",
            borderRadius: "10px",
            padding: "14px 16px",
            color: "var(--text-main)",
            fontSize: "13px",
            lineHeight: "1.6",
            fontFamily: "var(--font-mono)",
          }}
        />

        {notice && (
          <div style={{ fontSize: "12px", color: "var(--accent)" }}>{notice}</div>
        )}
        {error && (
          <div style={{ fontSize: "12px", color: "var(--danger, #e5484d)" }}>{error}</div>
        )}
      </div>

      {/* Right: Archived / Legacy Recall Records (inspectable & cleanable) */}
      <div style={{ width: "340px", flexShrink: 0, display: "flex", flexDirection: "column", gap: "12px" }}>
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "8px" }}>
          <h3 style={{ fontSize: "14px", fontWeight: 600, margin: 0, color: "var(--text-main)" }}>
            Archived Memory ({memories.length})
          </h3>
          {memories.length > 0 && (
            <button
              type="button"
              onClick={() => void handleClearLegacy()}
              style={{
                border: "1px solid var(--border-default)",
                background: "transparent",
                color: "var(--text-secondary)",
                borderRadius: "6px",
                fontSize: "11px",
                padding: "3px 8px",
                cursor: "pointer",
              }}
            >
              Clear all
            </button>
          )}
        </div>

        <form onSubmit={handleSearch} style={{ position: "relative" }}>
          <SearchIcon
            size={14}
            aria-hidden="true"
            style={{ position: "absolute", left: "12px", top: "50%", transform: "translateY(-50%)", color: "var(--text-muted)" }}
          />
          <input
            type="text"
            className="settings-input"
            placeholder="Search archived notes…"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            style={{ width: "100%", paddingLeft: "36px" }}
          />
        </form>

        <div style={{ display: "flex", flexDirection: "column", gap: "10px", overflowY: "auto", paddingRight: "4px", flex: 1 }}>
          {memories.length === 0 ? (
            <div
              style={{
                textAlign: "center",
                padding: "32px 16px",
                color: "var(--text-muted)",
                fontSize: "12.5px",
                lineHeight: "1.5",
                background: "var(--overlay-0_02)",
                borderRadius: "10px",
              }}
            >
              No archived recall records. Curated persona memory now lives in the editable <code>memory.md</code> notebook on the left.
            </div>
          ) : (
            memories.map((m) => (
              <div
                key={m.id}
                style={{
                  background: "var(--overlay-0_03)",
                  border: "1px solid var(--overlay-0_06)",
                  borderRadius: "8px",
                  padding: "12px",
                }}
              >
                <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center", marginBottom: "6px" }}>
                  <span style={{ fontSize: "11px", color: "var(--accent)", textTransform: "uppercase", fontWeight: 600, letterSpacing: "0.04em" }}>
                    {m.role} · {m.category}
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleDeleteLegacy(m.id)}
                    aria-label="Delete memory record"
                    title="Delete memory record"
                    style={{
                      border: 0,
                      background: "transparent",
                      color: "var(--text-tertiary)",
                      cursor: "pointer",
                      padding: "2px",
                    }}
                  >
                    <TrashIcon size={12} aria-hidden="true" />
                  </button>
                </div>
                <div style={{ fontSize: "12.5px", color: "var(--text-main)", lineHeight: "1.5", whiteSpace: "pre-wrap", wordBreak: "break-word" }}>
                  {m.content}
                </div>
                <div style={{ fontSize: "10px", color: "var(--text-muted)", marginTop: "8px", textAlign: "right" }}>
                  {new Date(m.created_at).toLocaleString()}
                </div>
              </div>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
