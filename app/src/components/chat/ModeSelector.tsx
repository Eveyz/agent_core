import { memo, useState, useEffect, useCallback, useId } from 'react';
import { invoke } from '@tauri-apps/api/core';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import MessageCircleIcon from 'lucide-react/dist/esm/icons/message-circle.mjs';
import ClipboardListIcon from 'lucide-react/dist/esm/icons/clipboard-list.mjs';
import WrenchIcon from 'lucide-react/dist/esm/icons/wrench.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';

export type AgentMode = 'ask' | 'plan' | 'build';

interface ModeOption {
  mode: AgentMode;
  label: string;
  icon: typeof MessageCircleIcon;
  description: string;
}

const MODES: ModeOption[] = [
  {
    mode: 'ask',
    label: 'Ask',
    icon: MessageCircleIcon,
    description: 'Read-only Q&A',
  },
  {
    mode: 'plan',
    label: 'Plan',
    icon: ClipboardListIcon,
    description: 'Research & plan.md',
  },
  {
    mode: 'build',
    label: 'Build',
    icon: WrenchIcon,
    description: 'Read, write, execute',
  },
];

const ModeSelector = memo(function ModeSelector() {
  const [mode, setMode] = useState<AgentMode>('build');
  const {
    open,
    close,
    toggle,
    wrapRef: containerRef,
    triggerRef,
    menuRef,
    handleTriggerKeyDown,
    handleMenuKeyDown,
  } = useDropdownMenu({
    itemSelector: '[role="menuitemradio"]',
    initialFocusSelector: '[role="menuitemradio"][aria-checked="true"]',
  });
  const triggerId = useId();
  const menuId = useId();

  useEffect(() => {
    invoke<string>('get_mode')
      .then((m) => setMode(m as AgentMode))
      .catch(() => setMode('build'));
  }, []);

  const handleSelect = useCallback(
    (newMode: AgentMode) => {
      close(true);
      if (newMode === mode) return;
      invoke('set_mode', { mode: newMode })
        .then(() => setMode(newMode))
        .catch((e) => console.error('Failed to set mode:', e));
    },
    [close, mode],
  );

  const current = MODES.find((m) => m.mode === mode) ?? MODES[2];
  const IconComponent = current.icon;

  return (
    <div className="mode-selector" ref={containerRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`mode-selector-trigger${open ? ' is-open' : ''}`}
        onClick={toggle}
        onKeyDown={handleTriggerKeyDown}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        title={`Mode: ${current.label}`}
      >
        <IconComponent size={13} className="mode-selector-icon" />
        <span className="mode-selector-label">{current.label}</span>
        <ChevronDownIcon size={12} className={`mode-selector-chevron${open ? ' open' : ''}`} />
      </button>

      {open && (
        <div
          id={menuId}
          ref={menuRef}
          className="mode-selector-dropdown"
          role="menu"
          aria-labelledby={triggerId}
          onKeyDown={handleMenuKeyDown}
        >
          <div className="mode-selector-header">Mode</div>
          {MODES.map((opt) => {
            const OptIcon = opt.icon;
            const isActive = opt.mode === mode;
            return (
              <button
                key={opt.mode}
                type="button"
                role="menuitemradio"
                aria-checked={isActive}
                className={`mode-selector-option${isActive ? ' active' : ''}`}
                onClick={() => handleSelect(opt.mode)}
              >
                <OptIcon size={14} className="mode-selector-option-icon" />
                <div className="mode-selector-option-text">
                  <span className="mode-selector-option-label">{opt.label}</span>
                  <span className="mode-selector-option-desc">{opt.description}</span>
                </div>
                {isActive && <CheckIcon size={14} className="mode-selector-check" />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
});

export default ModeSelector;
