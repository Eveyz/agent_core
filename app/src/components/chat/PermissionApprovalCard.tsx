import { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from 'react';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import ChevronLeftIcon from 'lucide-react/dist/esm/icons/chevron-left.mjs';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import MessageSquareIcon from 'lucide-react/dist/esm/icons/message-square.mjs';
import ShieldAlertIcon from 'lucide-react/dist/esm/icons/shield-alert.mjs';
import XIcon from 'lucide-react/dist/esm/icons/x.mjs';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';
import { ApprovalToolPreview } from './ApprovalToolPreview';

export interface ApprovalRespondOptions {
  feedback?: string;
  usePrefix?: boolean;
}

export interface PermissionApprovalCardProps {
  promptId: string;
  toolName: string;
  toolInput: unknown;
  dangerLevel?: string;
  explanation: string;
  suggestedPrefixRule?: string;
  suggestedExactRule?: string;
  riskFlags?: string[];
  subagentLabel?: string;
  isOverlay?: boolean;
  /** 'chat' enables full Session / 15m / Project / Always / Deny Always scopes; 'agent' scopes to this run only. */
  variant?: 'chat' | 'agent';
  resolvingChoice?: string;
  queueIndex?: number;
  queueTotal?: number;
  onQueueNavigate?: (nextIndex: number) => void;
  onRespond: (choice: string, options?: ApprovalRespondOptions) => void;
}

const DANGER_LABELS: Record<string, string> = {
  readonly: 'Read-Only',
  readwrite: 'File Write',
  network: 'Network',
  system: 'System',
  destructive: 'Destructive',
};

const RISK_FLAG_LABELS: Record<string, string> = {
  destructive: 'Destructive',
  'dynamic-eval': 'Dynamic Eval',
  substitution: 'Cmd Substitution',
  redirection: 'File Redirect',
  compound: 'Chained Cmds',
  background: 'Background &',
  pipe: 'Piped',
  network: 'Network',
  'external-mcp': 'External MCP',
};

export const PermissionApprovalCard = memo(function PermissionApprovalCard({
  promptId,
  toolName,
  toolInput,
  dangerLevel = '',
  explanation,
  suggestedPrefixRule,
  suggestedExactRule,
  riskFlags = [],
  subagentLabel,
  isOverlay = false,
  variant = 'chat',
  resolvingChoice,
  queueIndex = 0,
  queueTotal = 1,
  onQueueNavigate,
  onRespond,
}: PermissionApprovalCardProps) {
  const [usePrefix, setUsePrefix] = useState(false);
  const [feedbackOpen, setFeedbackOpen] = useState(false);
  const [feedbackText, setFeedbackText] = useState('');

  const {
    open: scopeMenuOpen,
    setOpen: setScopeMenuOpen,
    toggle: toggleScopeMenu,
    wrapRef: menuContainerRef,
    triggerRef: menuTriggerRef,
    menuRef: scopeMenuRef,
    handleTriggerKeyDown: handleScopeTriggerKeyDown,
    handleMenuKeyDown: handleScopeMenuKeyDown,
  } = useDropdownMenu({
    itemSelector: '[role="menuitem"]',
    closeOnFocusOut: false,
  });
  const feedbackInputRef = useRef<HTMLInputElement>(null);
  const titleId = useId();
  const feedbackInputId = useId();

  const normalizedDanger = dangerLevel.trim().toLowerCase();
  const isDestructive = normalizedDanger === 'destructive';
  const dangerText = DANGER_LABELS[normalizedDanger] ?? dangerLevel;
  const isBusy = Boolean(resolvingChoice);
  const allowPersistentScopes = variant === 'chat' && !isDestructive;
  const canUsePrefix = Boolean(suggestedPrefixRule) && !isDestructive;

  const activeRulePreview = useMemo(() => {
    if (usePrefix && canUsePrefix && suggestedPrefixRule) return suggestedPrefixRule;
    return suggestedExactRule;
  }, [usePrefix, canUsePrefix, suggestedPrefixRule, suggestedExactRule]);

  // Reset transient UI state whenever a different pending approval takes focus.
  useEffect(() => {
    setUsePrefix(false);
    setScopeMenuOpen(false);
    setFeedbackOpen(false);
    setFeedbackText('');
  }, [promptId, setScopeMenuOpen]);

  useEffect(() => {
    if (feedbackOpen) {
      feedbackInputRef.current?.focus();
    }
  }, [feedbackOpen]);

  const emitChoice = useCallback(
    (choice: string, options?: ApprovalRespondOptions) => {
      if (isBusy) return;
      setScopeMenuOpen(false);
      onRespond(choice, options);
    },
    [isBusy, onRespond, setScopeMenuOpen],
  );

  const handleScopedAllow = useCallback(
    (choice: string) => {
      if (usePrefix && canUsePrefix) {
        emitChoice(choice, { usePrefix: true });
      } else {
        emitChoice(choice);
      }
    },
    [usePrefix, canUsePrefix, emitChoice],
  );

  const handleSubmitFeedback = useCallback(
    (e: React.FormEvent) => {
      e.preventDefault();
      const trimmed = feedbackText.trim();
      if (!trimmed) {
        emitChoice('deny');
        return;
      }
      emitChoice('deny_with_feedback', { feedback: trimmed });
    },
    [feedbackText, emitChoice],
  );

  // Keyboard shortcuts when rendered as the active chat overlay (never intercepts typing).
  useEffect(() => {
    if (!isOverlay || isBusy) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return;
      const target = e.target as HTMLElement | null;
      const isTyping =
        target instanceof HTMLInputElement ||
        target instanceof HTMLTextAreaElement ||
        target?.isContentEditable;
      if (isTyping) {
        if (e.key === 'Escape' && feedbackOpen) {
          e.preventDefault();
          setFeedbackOpen(false);
        }
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;

      if (e.key === 'Escape') {
        e.preventDefault();
        if (scopeMenuOpen) {
          setScopeMenuOpen(false);
        } else if (feedbackOpen) {
          setFeedbackOpen(false);
        } else {
          emitChoice('deny');
        }
        return;
      }
      if (e.key === 'y' || e.key === 'Y') {
        if (!isDestructive) {
          e.preventDefault();
          emitChoice('allow_once');
        }
        return;
      }
      if (e.key === 'Enter' && !isDestructive && !scopeMenuOpen && !feedbackOpen) {
        // Only trigger Enter shortcut when focus isn't already on a specific button or summary
        if (!(target instanceof HTMLButtonElement) && target?.tagName !== 'SUMMARY') {
          e.preventDefault();
          emitChoice('allow_once');
        }
        return;
      }
      if ((e.key === 's' || e.key === 'S') && !isDestructive) {
        e.preventDefault();
        handleScopedAllow('allow_session');
        return;
      }
      if (e.key === 'n' || e.key === 'N') {
        e.preventDefault();
        emitChoice('deny');
        return;
      }
      if (e.key === 'f' || e.key === 'F') {
        e.preventDefault();
        setFeedbackOpen(true);
        return;
      }
      if (queueTotal > 1 && onQueueNavigate) {
        if (e.key === '[') {
          e.preventDefault();
          onQueueNavigate((queueIndex - 1 + queueTotal) % queueTotal);
        } else if (e.key === ']') {
          e.preventDefault();
          onQueueNavigate((queueIndex + 1) % queueTotal);
        }
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [
    isOverlay,
    isBusy,
    isDestructive,
    scopeMenuOpen,
    feedbackOpen,
    emitChoice,
    handleScopedAllow,
    queueIndex,
    queueTotal,
    onQueueNavigate,
  ]);

  const rawJson = useMemo(
    () =>
      typeof toolInput === 'string'
        ? toolInput
        : JSON.stringify(toolInput ?? {}, null, 2),
    [toolInput],
  );

  const containerClass = [
    variant === 'agent'
      ? 'agent-approval-card'
      : isOverlay
      ? 'approval-overlay-card'
      : 'approval-block',
    'perm-approval-card',
    normalizedDanger ? `perm-tone-${normalizedDanger}` : '',
  ]
    .filter(Boolean)
    .join(' ');

  return (
    <section
      className={containerClass}
      role={isOverlay ? 'dialog' : 'region'}
      aria-labelledby={titleId}
      aria-busy={isBusy}
    >
      {/* Header */}
      <div className="approval-header perm-header">
        <div className="perm-header-left">
          <h4 id={titleId} className="approval-title">
            {isDestructive && (
              <ShieldAlertIcon size={15} className="perm-danger-icon" aria-hidden="true" />
            )}
            <span>
              Approval Required:{' '}
              <span className="perm-tool-name">{toolName || 'tool'}</span>
            </span>
          </h4>
          {subagentLabel && (
            <span className="perm-subagent-chip">Subagent: {subagentLabel}</span>
          )}
        </div>

        <div className="perm-header-right">
          {queueTotal > 1 && onQueueNavigate && (
            <div className="perm-queue-nav" role="group" aria-label="Pending approvals queue">
              <button
                type="button"
                className="perm-queue-btn"
                aria-label="Previous pending approval"
                onClick={() => onQueueNavigate((queueIndex - 1 + queueTotal) % queueTotal)}
              >
                <ChevronLeftIcon size={13} aria-hidden="true" />
              </button>
              <span className="perm-queue-count">
                {queueIndex + 1} / {queueTotal}
              </span>
              <button
                type="button"
                className="perm-queue-btn"
                aria-label="Next pending approval"
                onClick={() => onQueueNavigate((queueIndex + 1) % queueTotal)}
              >
                <ChevronRightIcon size={13} aria-hidden="true" />
              </button>
            </div>
          )}
          {dangerLevel ? (
            <span className={`danger-badge danger-${normalizedDanger}`}>{dangerText}</span>
          ) : null}
        </div>
      </div>

      {/* Explanation & risk flags */}
      <p className="approval-explanation">{explanation}</p>

      {riskFlags.length > 0 && (
        <div className="perm-risk-flags" aria-label="Detected risk flags">
          {riskFlags.map((flag) => (
            <span key={flag} className={`perm-risk-chip perm-risk-${flag}`}>
              {RISK_FLAG_LABELS[flag] ?? flag}
            </span>
          ))}
        </div>
      )}

      {/* Tool-specific preview */}
      <ApprovalToolPreview toolName={toolName} toolInput={toolInput} />

      {/* Native collapsible Raw JSON disclosure (content-first noise reduction) */}
      <details className="perm-raw-details">
        <summary>Raw JSON</summary>
        <pre>{rawJson}</pre>
      </details>

      {/* Rule transparency bar */}
      {activeRulePreview && !isDestructive && (
        <div className="perm-rule-strip">
          <span className="perm-rule-label">Rule scope:</span>
          <code className="perm-rule-code">{activeRulePreview}</code>
          {canUsePrefix && (
            <div className="perm-rule-toggle" role="group" aria-label="Rule specificity">
              <button
                type="button"
                className={`perm-rule-pill ${!usePrefix ? 'active' : ''}`}
                aria-pressed={!usePrefix}
                onClick={() => setUsePrefix(false)}
              >
                Exact
              </button>
              <button
                type="button"
                className={`perm-rule-pill ${usePrefix ? 'active' : ''}`}
                aria-pressed={usePrefix}
                onClick={() => setUsePrefix(true)}
              >
                Prefix
              </button>
            </div>
          )}
        </div>
      )}

      {/* Inline Deny-with-Feedback form */}
      {feedbackOpen && (
        <form className="perm-feedback-form" onSubmit={handleSubmitFeedback}>
          <label htmlFor={feedbackInputId} className="visually-hidden">
            Tell the agent what to do instead
          </label>
          <input
            ref={feedbackInputRef}
            id={feedbackInputId}
            type="text"
            className="perm-feedback-input"
            value={feedbackText}
            onChange={(e) => setFeedbackText(e.target.value)}
            placeholder="Tell the agent what to do instead (e.g., run only unit tests)…"
            disabled={isBusy}
          />
          <button type="submit" className="btn-deny perm-feedback-send" disabled={isBusy}>
            Send Guidance
          </button>
          <button
            type="button"
            className="perm-icon-ghost"
            aria-label="Cancel guidance"
            onClick={() => setFeedbackOpen(false)}
          >
            <XIcon size={14} aria-hidden="true" />
          </button>
        </form>
      )}

      {/* Action bar: clear visual hierarchy (only Allow Once is accent-filled) */}
      <div className={variant === 'agent' ? 'agent-approval-actions perm-actions' : 'approval-actions perm-actions'}>
        <div className="perm-actions-left">
          <button
            type="button"
            className="btn-deny"
            disabled={isBusy}
            aria-pressed={resolvingChoice === 'deny'}
            onClick={() => emitChoice('deny')}
          >
            <span>Deny</span>
            {isOverlay && <kbd className="perm-kbd" aria-hidden="true">Esc</kbd>}
          </button>
          <button
            type="button"
            className="perm-btn-subtle"
            disabled={isBusy}
            aria-expanded={feedbackOpen}
            onClick={() => setFeedbackOpen((open) => !open)}
          >
            <MessageSquareIcon size={13} aria-hidden="true" />
            <span>Tell agent instead</span>
            {isOverlay && <kbd className="perm-kbd" aria-hidden="true">F</kbd>}
          </button>
        </div>

        <div className="perm-actions-right">
          {variant === 'agent' ? (
            <button
              type="button"
              className="perm-btn-secondary"
              disabled={isBusy}
              aria-pressed={resolvingChoice === 'allow_session'}
              onClick={() => handleScopedAllow('allow_session')}
            >
              Allow for this run
            </button>
          ) : (
            <div className="perm-split-group" ref={menuContainerRef}>
              {!isDestructive && (
                <button
                  type="button"
                  className="perm-btn-secondary perm-split-main"
                  disabled={isBusy}
                  aria-pressed={resolvingChoice === 'allow_session'}
                  onClick={() => handleScopedAllow('allow_session')}
                >
                  <span>Allow Session</span>
                  {isOverlay && <kbd className="perm-kbd" aria-hidden="true">S</kbd>}
                </button>
              )}
              <button
                ref={menuTriggerRef}
                type="button"
                className={`perm-btn-secondary ${isDestructive ? '' : 'perm-split-caret'}`}
                disabled={isBusy}
                aria-haspopup="menu"
                aria-expanded={scopeMenuOpen}
                aria-label="More approval scopes"
                onClick={toggleScopeMenu}
                onKeyDown={handleScopeTriggerKeyDown}
              >
                {isDestructive ? <span>More</span> : null}
                <ChevronDownIcon size={13} aria-hidden="true" />
              </button>

              {scopeMenuOpen && (
                <div
                  ref={scopeMenuRef}
                  className="perm-scope-menu"
                  role="menu"
                  aria-label="Approval scope options"
                  onKeyDown={handleScopeMenuKeyDown}
                >
                  {!isDestructive && (
                    <>
                      <button
                        type="button"
                        role="menuitem"
                        className="perm-scope-item"
                        onClick={() => handleScopedAllow('allow_session')}
                      >
                        <span className="perm-scope-item-title">Allow for Session</span>
                        <span className="perm-scope-item-desc">Valid until this chat ends</span>
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        className="perm-scope-item"
                        onClick={() => handleScopedAllow('allow_for_15m')}
                      >
                        <span className="perm-scope-item-title">Allow for 15 minutes</span>
                        <span className="perm-scope-item-desc">Temporary timed approval</span>
                      </button>
                      {allowPersistentScopes && (
                        <>
                          <button
                            type="button"
                            role="menuitem"
                            className="perm-scope-item"
                            onClick={() => handleScopedAllow('allow_project')}
                          >
                            <span className="perm-scope-item-title">Allow for Project</span>
                            <span className="perm-scope-item-desc">Saved to .agverse/permissions.local.toml</span>
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            className="perm-scope-item"
                            onClick={() => handleScopedAllow('allow_persistent')}
                          >
                            <span className="perm-scope-item-title">Always Allow (Global)</span>
                            <span className="perm-scope-item-desc">Saved to ~/.agverse/config.toml</span>
                          </button>
                        </>
                      )}
                      <hr className="perm-scope-sep" aria-hidden="true" />
                    </>
                  )}
                  <button
                    type="button"
                    role="menuitem"
                    className="perm-scope-item perm-scope-item-danger"
                    onClick={() => emitChoice('deny_persistent')}
                  >
                    <span className="perm-scope-item-title">Deny Always (Blacklist)</span>
                    <span className="perm-scope-item-desc">Block permanently across all runs</span>
                  </button>
                </div>
              )}
            </div>
          )}

          <button
            type="button"
            className={`btn-allow ${isDestructive ? 'btn-allow-destructive' : ''}`}
            disabled={isBusy}
            aria-pressed={resolvingChoice === 'allow_once'}
            onClick={() => emitChoice('allow_once')}
          >
            <span>{isDestructive ? 'Allow Once (Confirm)' : 'Allow Once'}</span>
            {isOverlay && !isDestructive && (
              <kbd className="perm-kbd perm-kbd-accent" aria-hidden="true">Enter</kbd>
            )}
          </button>
        </div>
      </div>

      {resolvingChoice && (
        <small className="agent-approval-resolving" role="status" aria-live="polite">
          Applying your choice…
        </small>
      )}
    </section>
  );
});

export default PermissionApprovalCard;
