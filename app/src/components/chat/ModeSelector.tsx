import { memo, useState, useRef, useEffect, useCallback, useId } from 'react';
import { invoke } from '@tauri-apps/api/core';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import MessageCircleIcon from 'lucide-react/dist/esm/icons/message-circle.mjs';
import ClipboardListIcon from 'lucide-react/dist/esm/icons/clipboard-list.mjs';
import WrenchIcon from 'lucide-react/dist/esm/icons/wrench.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';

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
  const [open, setOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const openedByKeyboardRef = useRef(false);
  const triggerId = useId();
  const menuId = useId();

  useEffect(() => {
    invoke<string>('get_mode')
      .then((m) => setMode(m as AgentMode))
      .catch(() => setMode('build'));
  }, []);

  useEffect(() => {
    if (!open) return;
    const handleClick = (e: MouseEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const handleFocusOut = (e: FocusEvent) => {
      if (containerRef.current && !containerRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', handleClick);
    document.addEventListener('focusin', handleFocusOut);
    return () => {
      document.removeEventListener('mousedown', handleClick);
      document.removeEventListener('focusin', handleFocusOut);
    };
  }, [open]);

  useEffect(() => {
    if (!open || !openedByKeyboardRef.current) return;
    openedByKeyboardRef.current = false;
    requestAnimationFrame(() => {
      const checked = menuRef.current?.querySelector<HTMLButtonElement>(
        '[role="menuitemradio"][aria-checked="true"]',
      );
      const first = menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitemradio"]');
      (checked ?? first)?.focus({ preventScroll: true });
    });
  }, [open]);

  const handleSelect = useCallback(
    (newMode: AgentMode) => {
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
      if (newMode === mode) return;
      invoke('set_mode', { mode: newMode })
        .then(() => setMode(newMode))
        .catch((e) => console.error('Failed to set mode:', e));
    },
    [mode],
  );

  const handleTriggerKeyDown = useCallback(
    (e: React.KeyboardEvent<HTMLButtonElement>) => {
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        openedByKeyboardRef.current = true;
        setOpen(true);
      } else if (e.key === 'Enter' || e.key === ' ') {
        openedByKeyboardRef.current = !open;
      } else if (e.key === 'Escape' && open) {
        e.preventDefault();
        setOpen(false);
      }
    },
    [open],
  );

  const handleMenuKeyDown = useCallback((e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
      return;
    }
    if (e.key === 'Tab') {
      setOpen(false);
      return;
    }
    const items = Array.from(
      menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]') ?? [],
    );
    if (items.length === 0) return;
    const idx = items.findIndex((el) => el === document.activeElement);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      items[(idx + 1) % items.length]?.focus({ preventScroll: true });
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      items[(idx - 1 + items.length) % items.length]?.focus({ preventScroll: true });
    } else if (e.key === 'Home') {
      e.preventDefault();
      items[0]?.focus({ preventScroll: true });
    } else if (e.key === 'End') {
      e.preventDefault();
      items[items.length - 1]?.focus({ preventScroll: true });
    }
  }, []);

  const current = MODES.find((m) => m.mode === mode) ?? MODES[2];
  const IconComponent = current.icon;

  return (
    <div className="mode-selector" ref={containerRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`mode-selector-trigger${open ? ' is-open' : ''}`}
        onClick={() => {
          openedByKeyboardRef.current = false;
          setOpen((v) => !v);
        }}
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
