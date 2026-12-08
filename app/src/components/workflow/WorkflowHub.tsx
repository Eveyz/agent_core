import { memo, useMemo, useState } from 'react';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import TrashIcon from 'lucide-react/dist/esm/icons/trash-2.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import RepeatIcon from 'lucide-react/dist/esm/icons/repeat.mjs';
import LayersIcon from 'lucide-react/dist/esm/icons/layers.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import ArrowRightIcon from 'lucide-react/dist/esm/icons/arrow-right.mjs';
import { getAdkTemplates } from '../../features/workflow/templates';
import type {
  WorkflowLibraryEntry,
  WorkflowTemplate,
} from '../../features/workflow/types';

interface WorkflowHubProps {
  entries: WorkflowLibraryEntry[];
  loading: boolean;
  onCreateBlank: () => void;
  onCreateFromTemplate: (template: WorkflowTemplate) => void;
  onOpenWorkflow: (workflowId: string) => void;
  onDuplicateWorkflow: (entry: WorkflowLibraryEntry) => void;
  onRequestDelete: (entry: WorkflowLibraryEntry) => void;
}

const PATTERN_ICON = {
  sequential: ArrowRightIcon,
  parallel: LayersIcon,
  loop: RepeatIcon,
  hitl: ShieldCheckIcon,
};

function formatRelativeTime(iso: string): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (Number.isNaN(ts)) return iso;
  const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
  if (diffSec < 60) return 'just now';
  if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
  if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
  return `${Math.floor(diffSec / 86400)}d ago`;
}

export const WorkflowHub = memo(function WorkflowHub({
  entries,
  loading,
  onCreateBlank,
  onCreateFromTemplate,
  onOpenWorkflow,
  onDuplicateWorkflow,
  onRequestDelete,
}: WorkflowHubProps) {
  const [search, setSearch] = useState('');
  const [scopeFilter, setScopeFilter] = useState<'all' | 'project' | 'user'>('all');
  const templates = useMemo(() => getAdkTemplates(), []);

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return entries.filter((entry) => {
      if (scopeFilter !== 'all' && entry.scope.kind !== scopeFilter) return false;
      if (!q) return true;
      return (
        entry.name.toLowerCase().includes(q) ||
        entry.description.toLowerCase().includes(q)
      );
    });
  }, [entries, search, scopeFilter]);

  return (
    <div className="wf-hub">
      <header className="wf-hub-header">
        <div>
          <h1 className="wf-hub-title">Agent Workflow Studio</h1>
          <p className="wf-hub-subtitle">
            Build, test, and publish multi-agent workflows with Sequential, Parallel, Loop, Router, and Human Approval blocks.
          </p>
        </div>
        <button
          type="button"
          className="wf-toolbar-btn primary"
          onClick={onCreateBlank}
        >
          <PlusIcon size={14} aria-hidden="true" />
          New Workflow
        </button>
      </header>

      <section className="wf-hub-section" aria-label="Starter templates">
        <div className="wf-hub-section-head">
          <h2 className="wf-hub-section-title">ADK Starter Templates</h2>
        </div>
        <div className="wf-template-grid">
          {templates.map((tpl) => {
            const Icon = PATTERN_ICON[tpl.pattern];
            return (
              <button
                key={tpl.id}
                type="button"
                className="wf-template-card"
                onClick={() => onCreateFromTemplate(tpl)}
              >
                <span className="wf-template-badge">
                  <Icon size={11} aria-hidden="true" />
                  {tpl.pattern}
                </span>
                <span className="wf-template-name">{tpl.name}</span>
                <span className="wf-template-desc">{tpl.tagline}</span>
              </button>
            );
          })}
        </div>
      </section>

      <section className="wf-hub-section" aria-label="Workflow library">
        <div className="wf-hub-section-head">
          <h2 className="wf-hub-section-title">
            Your Workflows ({filtered.length})
          </h2>
          <div className="wf-hub-controls">
            <input
              type="search"
              className="wf-search-input"
              placeholder="Search workflows..."
              aria-label="Search workflows"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <div className="wf-scope-pills" role="group" aria-label="Filter by scope">
              {(['all', 'project', 'user'] as const).map((scope) => (
                <button
                  key={scope}
                  type="button"
                  className="wf-scope-pill"
                  aria-pressed={scopeFilter === scope}
                  onClick={() => setScopeFilter(scope)}
                >
                  {scope === 'all' ? 'All' : scope === 'project' ? 'Project' : 'Personal'}
                </button>
              ))}
            </div>
          </div>
        </div>

        {loading && entries.length === 0 ? (
          <div className="wf-hub-empty">Loading workflows…</div>
        ) : filtered.length === 0 ? (
          <div className="wf-hub-empty">
            {entries.length === 0
              ? 'No workflows yet. Pick a starter template above or create a blank workflow.'
              : 'No workflows match your current filter.'}
          </div>
        ) : (
          <div className="wf-card-grid">
            {filtered.map((entry) => {
              const stepCount =
                entry.step_count ??
                entry.workflow?.steps?.length ??
                entry.program?.nodes?.length ??
                0;
              const isPublished = Boolean(entry.latest_revision);
              const hasUnpublished = isPublished && entry.draft_status !== 'published';
              return (
                <article key={entry.workflow_id} className="wf-library-card">
                  <div className="wf-library-card-top">
                    <button
                      type="button"
                      className="wf-library-card-title-btn"
                      onClick={() => onOpenWorkflow(entry.workflow_id)}
                    >
                      <span className="wf-library-card-title">
                        {entry.name || 'Untitled Workflow'}
                      </span>
                      <span className="wf-library-card-desc">
                        {entry.description || `${stepCount} step${stepCount === 1 ? '' : 's'}`}
                      </span>
                    </button>
                  </div>

                  <div className="wf-library-card-badges">
                    {isPublished ? (
                      <span className="wf-badge published">
                        Published r{entry.latest_revision!.revision_number}
                      </span>
                    ) : (
                      <span className="wf-badge draft">Draft</span>
                    )}
                    {hasUnpublished && (
                      <span className="wf-badge draft">Unpublished edits</span>
                    )}
                    <span className="wf-badge">
                      {entry.scope.kind === 'project' ? 'Project' : 'Personal'}
                    </span>
                    <span className="wf-badge">
                      <GitBranchIcon size={10} aria-hidden="true" />
                      {stepCount} step{stepCount === 1 ? '' : 's'}
                    </span>
                  </div>

                  <div className="wf-library-card-footer">
                    <span>Updated {formatRelativeTime(entry.updated_at)}</span>
                    <div className="wf-library-card-actions">
                      <button
                        type="button"
                        className="wf-icon-btn"
                        aria-label={`Duplicate ${entry.name}`}
                        title="Duplicate"
                        onClick={() => onDuplicateWorkflow(entry)}
                      >
                        <CopyIcon size={13} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        className="wf-icon-btn danger"
                        aria-label={`Delete ${entry.name}`}
                        title="Delete"
                        onClick={() => onRequestDelete(entry)}
                      >
                        <TrashIcon size={13} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        className="wf-toolbar-btn"
                        onClick={() => onOpenWorkflow(entry.workflow_id)}
                      >
                        Open
                      </button>
                    </div>
                  </div>
                </article>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
});
