import { memo, useMemo, useState } from 'react';
import BotIcon from 'lucide-react/dist/esm/icons/bot.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import RepeatIcon from 'lucide-react/dist/esm/icons/repeat.mjs';
import FlagIcon from 'lucide-react/dist/esm/icons/flag.mjs';
import type { AgentDef } from '../../features/agents/types';
import type { DraftStepKind } from '../../features/workflow/types';

interface BlockPaletteProps {
  agents: AgentDef[];
  onQuickAddKind: (kind: DraftStepKind) => void;
  onQuickAddAgent: (agent: AgentDef) => void;
}

const PRIMITIVES: Array<{
  kind: DraftStepKind;
  name: string;
  hint: string;
  color: string;
  Icon: typeof BotIcon;
}> = [
  {
    kind: 'agent',
    name: 'LLM Agent',
    hint: 'Inline or saved AI specialist',
    color: 'var(--accent)',
    Icon: BotIcon,
  },
  {
    kind: 'loop',
    name: 'Loop Agent',
    hint: 'Iterative Draft ↔ Critic loop',
    color: '#8b5cf6',
    Icon: RepeatIcon,
  },
  {
    kind: 'router',
    name: 'Condition Router',
    hint: 'Branch by output or state rules',
    color: 'var(--warning)',
    Icon: GitBranchIcon,
  },
  {
    kind: 'approval',
    name: 'Human Approval',
    hint: 'Pause & collect user decision',
    color: '#ec4899',
    Icon: ShieldCheckIcon,
  },
  {
    kind: 'output',
    name: 'Final Output',
    hint: 'Format final workflow answer',
    color: 'var(--success)',
    Icon: FlagIcon,
  },
];

export const BlockPalette = memo(function BlockPalette({
  agents,
  onQuickAddKind,
  onQuickAddAgent,
}: BlockPaletteProps) {
  const [agentQuery, setAgentQuery] = useState('');

  const filteredAgents = useMemo(() => {
    const q = agentQuery.trim().toLowerCase();
    if (!q) return agents;
    return agents.filter(
      (a) =>
        a.name.toLowerCase().includes(q) ||
        a.description.toLowerCase().includes(q),
    );
  }, [agents, agentQuery]);

  return (
    <aside className="wf-palette" aria-label="Workflow building blocks">
      <div>
        <div className="wf-palette-section-title">ADK Workflow Blocks</div>
        <div className="wf-palette-list">
          {PRIMITIVES.map(({ kind, name, hint, color, Icon }) => (
            <button
              key={kind}
              type="button"
              draggable
              className="wf-palette-item"
              title="Drag onto canvas or click to add"
              onClick={() => onQuickAddKind(kind)}
              onDragStart={(e) => {
                const payload = JSON.stringify({ kind });
                e.dataTransfer.setData('application/adk-workflow', payload);
                e.dataTransfer.setData('text/plain', payload);
                e.dataTransfer.effectAllowed = 'copy';
              }}
            >
              <span
                className="wf-palette-item-icon"
                style={{
                  background: `color-mix(in srgb, ${color} 15%, transparent)`,
                  color,
                }}
              >
                <Icon size={14} aria-hidden="true" />
              </span>
              <span className="wf-palette-item-text">
                <span className="wf-palette-item-name">{name}</span>
                <span className="wf-palette-item-hint">{hint}</span>
              </span>
            </button>
          ))}
        </div>
      </div>

      <div>
        <div className="wf-palette-section-title">
          Saved Agents ({agents.length})
        </div>
        {agents.length > 4 && (
          <input
            type="search"
            className="wf-input"
            style={{ marginBottom: 8 }}
            placeholder="Filter saved agents..."
            aria-label="Filter saved agents"
            value={agentQuery}
            onChange={(e) => setAgentQuery(e.target.value)}
          />
        )}
        <div className="wf-palette-list">
          {filteredAgents.length === 0 ? (
            <div className="wf-help">
              No saved agents found. Use <strong>LLM Agent</strong> above to define inline agents right on the canvas.
            </div>
          ) : (
            filteredAgents.map((agent) => {
              const color = agent.color || 'var(--accent)';
              return (
                <button
                  key={agent.id}
                  type="button"
                  draggable
                  className="wf-palette-item"
                  title="Drag onto canvas or click to add"
                  onClick={() => onQuickAddAgent(agent)}
                  onDragStart={(e) => {
                    const payload = JSON.stringify({
                      kind: 'agent',
                      agentId: agent.id,
                    });
                    e.dataTransfer.setData('application/adk-workflow', payload);
                    e.dataTransfer.setData('text/plain', payload);
                    e.dataTransfer.effectAllowed = 'copy';
                  }}
                >
                  <span
                    className="wf-palette-item-icon"
                    style={{
                      background: `color-mix(in srgb, ${color} 15%, transparent)`,
                      color,
                    }}
                  >
                    <BotIcon size={14} aria-hidden="true" />
                  </span>
                  <span className="wf-palette-item-text">
                    <span className="wf-palette-item-name">{agent.name}</span>
                    <span className="wf-palette-item-hint">
                      {agent.model || 'Default model'}
                    </span>
                  </span>
                </button>
              );
            })
          )}
        </div>
      </div>
    </aside>
  );
});
