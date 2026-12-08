import { memo } from 'react';
import ArrowLeftIcon from 'lucide-react/dist/esm/icons/arrow-left.mjs';
import PanelLeftIcon from 'lucide-react/dist/esm/icons/panel-left.mjs';
import LayoutGridIcon from 'lucide-react/dist/esm/icons/layout-grid.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import SaveIcon from 'lucide-react/dist/esm/icons/save.mjs';
import UploadIcon from 'lucide-react/dist/esm/icons/upload.mjs';
import PlayIcon from 'lucide-react/dist/esm/icons/play.mjs';
import SquareIcon from 'lucide-react/dist/esm/icons/square.mjs';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader-2.mjs';
import type { PublishedWorkflowReceipt } from '../../features/workflow/types';

interface WorkflowToolbarProps {
  name: string;
  onNameChange: (name: string) => void;
  dirty: boolean;
  saving: boolean;
  publishing: boolean;
  isExecuting: boolean;
  latestRevision?: PublishedWorkflowReceipt | null;
  draftStatus?: string;
  showPalette: boolean;
  onTogglePalette: () => void;
  onBackToHub: () => void;
  onAutoLayout: () => void;
  onValidate: () => void;
  onSave: () => void;
  onPublish: () => void;
  onRun: () => void;
  onStop: () => void;
}

export const WorkflowToolbar = memo(function WorkflowToolbar({
  name,
  onNameChange,
  dirty,
  saving,
  publishing,
  isExecuting,
  latestRevision,
  draftStatus,
  showPalette,
  onTogglePalette,
  onBackToHub,
  onAutoLayout,
  onValidate,
  onSave,
  onPublish,
  onRun,
  onStop,
}: WorkflowToolbarProps) {
  return (
    <div
      className="wf-toolbar"
      role="toolbar"
      aria-label="Workflow Studio controls"
    >
      <div className="wf-toolbar-group" role="group" aria-label="Workflow identity">
        <button
          type="button"
          className="wf-toolbar-btn"
          onClick={onBackToHub}
          title="Back to Workflows"
          aria-label="Back to Workflows"
        >
          <ArrowLeftIcon size={14} aria-hidden="true" />
          Hub
        </button>

        <input
          type="text"
          className="wf-toolbar-name"
          value={name}
          aria-label="Workflow name"
          placeholder="Workflow name"
          onChange={(e) => onNameChange(e.target.value)}
        />

        {dirty ? (
          <span className="wf-badge draft">Unsaved</span>
        ) : latestRevision ? (
          <span className="wf-badge published">
            r{latestRevision.revision_number}
            {draftStatus && draftStatus !== 'published' ? ' · draft' : ''}
          </span>
        ) : (
          <span className="wf-badge">Draft</span>
        )}
      </div>

      <span className="wf-toolbar-sep" role="separator" aria-orientation="vertical" />

      <div className="wf-toolbar-group" role="group" aria-label="Canvas tools">
        <button
          type="button"
          className="wf-toolbar-btn"
          aria-pressed={showPalette}
          aria-label="Toggle blocks palette"
          title="Toggle blocks palette"
          onClick={onTogglePalette}
        >
          <PanelLeftIcon size={14} aria-hidden="true" />
          Blocks
        </button>

        <button
          type="button"
          className="wf-toolbar-btn"
          onClick={onAutoLayout}
          title="Auto-arrange workflow layout"
        >
          <LayoutGridIcon size={14} aria-hidden="true" />
          Layout
        </button>

        <button
          type="button"
          className="wf-toolbar-btn"
          onClick={onValidate}
          title="Validate graph and step configurations"
        >
          <ShieldCheckIcon size={14} aria-hidden="true" />
          Validate
        </button>
      </div>

      <div className="wf-toolbar-spacer" />

      <div className="wf-toolbar-group" role="group" aria-label="Save and run actions">
        <button
          type="button"
          className="wf-toolbar-btn"
          aria-disabled={saving || !dirty}
          onClick={() => {
            if (!saving && dirty) onSave();
          }}
        >
          {saving ? (
            <LoaderIcon size={14} className="wf-spin" aria-hidden="true" />
          ) : (
            <SaveIcon size={14} aria-hidden="true" />
          )}
          {saving ? 'Saving…' : 'Save'}
        </button>

        <button
          type="button"
          className="wf-toolbar-btn"
          aria-disabled={publishing || isExecuting}
          title="Publish an immutable revision for @workflow chat reuse"
          onClick={() => {
            if (!publishing && !isExecuting) onPublish();
          }}
        >
          {publishing ? (
            <LoaderIcon size={14} className="wf-spin" aria-hidden="true" />
          ) : (
            <UploadIcon size={14} aria-hidden="true" />
          )}
          {publishing ? 'Publishing…' : 'Publish'}
        </button>

        {!isExecuting ? (
          <button
            type="button"
            className="wf-toolbar-btn run"
            onClick={onRun}
          >
            <PlayIcon size={13} fill="currentColor" aria-hidden="true" />
            Test Run
          </button>
        ) : (
          <button
            type="button"
            className="wf-toolbar-btn stop"
            onClick={onStop}
          >
            <SquareIcon size={13} fill="currentColor" aria-hidden="true" />
            Stop
          </button>
        )}
      </div>
    </div>
  );
});
