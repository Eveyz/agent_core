import { memo } from 'react';
import LockIcon from 'lucide-react/dist/esm/icons/lock.mjs';
import ShieldAlertIcon from 'lucide-react/dist/esm/icons/shield-alert.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import type { CronPermissionProfile } from '../../features/schedules/schedulesSlice';

export const SecurityProfilePicker = memo(function SecurityProfilePicker({
  value,
  onChange,
}: {
  value: CronPermissionProfile;
  onChange: (next: CronPermissionProfile) => void;
}) {
  return (
    <div className="sched-field">
      <span className="sched-label">
        Unattended Security Profile (Fail-Closed · Zero Popup Deadlocks)
      </span>
      <div className="sched-radio-grid" role="radiogroup" aria-label="Security profile">
        <label className="sched-radio-card">
          <input
            type="radio"
            name="permission_level"
            value="read_only_safe"
            checked={value === 'read_only_safe'}
            onChange={() => onChange('read_only_safe')}
          />
          <span className="sched-radio-title">
            <ShieldCheckIcon size={14} aria-hidden="true" style={{ color: 'var(--success)' }} />
            Read-Only Safe
          </span>
          <span className="sched-radio-desc">
            Recommended. Ask mode + Read-Only OS sandbox. Cannot modify files or run destructive shell commands.
          </span>
        </label>

        <label className="sched-radio-card">
          <input
            type="radio"
            name="permission_level"
            value="workspace_auto"
            checked={value === 'workspace_auto'}
            onChange={() => onChange('workspace_auto')}
          />
          <span className="sched-radio-title">
            <ShieldAlertIcon size={14} aria-hidden="true" style={{ color: 'var(--warning)' }} />
            Workspace Auto (Sandboxed)
          </span>
          <span className="sched-radio-desc">
            Allows edits &amp; tests inside the workspace with OS write-sandbox &amp; secret env scrubbing enabled.
          </span>
        </label>

        <label className="sched-radio-card">
          <input
            type="radio"
            name="permission_level"
            value="strict"
            checked={value === 'strict'}
            onChange={() => onChange('strict')}
          />
          <span className="sched-radio-title">
            <LockIcon size={14} aria-hidden="true" />
            Strict Whitelist
          </span>
          <span className="sched-radio-desc">
            Developer mode + OS sandbox; any non-whitelisted mutating tool is automatically denied &amp; logged.
          </span>
        </label>
      </div>
    </div>
  );
});
