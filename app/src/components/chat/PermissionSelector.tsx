import { memo, useState, useCallback, useRef, useEffect, useMemo, useId } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import ShieldIcon from 'lucide-react/dist/esm/icons/shield.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { setPermissionLevel } from '../../features/settings/settingsSlice';
import {
  PERMISSION_LEVELS,
  resolveActivePermissionLevel,
  type PermissionPreset,
} from '../../features/settings/permissionLevels';

export const PermissionSelector = memo(function PermissionSelector() {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const config = useSelector((state: RootState) => state.settings.config);

  const [open, setOpen] = useState(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const openedByKeyboardRef = useRef(false);
  const triggerId = useId();
  const menuId = useId();

  const activeLevelId = useMemo(
    () =>
      resolveActivePermissionLevel(
        config?.permissions?.mode,
        config?.permissions?.auto_allow_up_to,
      ),
    [config?.permissions?.auto_allow_up_to, config?.permissions?.mode],
  );

  const activePreset = useMemo(
    () => PERMISSION_LEVELS.find((lvl) => lvl.id === activeLevelId) ?? null,
    [activeLevelId],
  );

  useEffect(() => {
    if (!open) return;
    const handleOutsideClick = (e: MouseEvent) => {
      if (wrapperRef.current && !wrapperRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const handleOutsideFocus = (e: FocusEvent) => {
      if (wrapperRef.current && !wrapperRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener('mousedown', handleOutsideClick);
    document.addEventListener('focusin', handleOutsideFocus);
    return () => {
      document.removeEventListener('mousedown', handleOutsideClick);
      document.removeEventListener('focusin', handleOutsideFocus);
    };
  }, [open]);

  // Focus the checked or first radio item only on keyboard open.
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
    (preset: PermissionPreset) => {
      setOpen(false);
      triggerRef.current?.focus({ preventScroll: true });
      if (!config) return;
      dispatch(
        setPermissionLevel({
          mode: preset.mode,
          autoAllowUpTo: preset.auto_allow_up_to,
          currentConfig: config,
        }),
      );
    },
    [config, dispatch],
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

    const currentIdx = items.findIndex((el) => el === document.activeElement);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      items[(currentIdx + 1) % items.length]?.focus({ preventScroll: true });
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      items[(currentIdx - 1 + items.length) % items.length]?.focus({ preventScroll: true });
    } else if (e.key === 'Home') {
      e.preventDefault();
      items[0]?.focus({ preventScroll: true });
    } else if (e.key === 'End') {
      e.preventDefault();
      items[items.length - 1]?.focus({ preventScroll: true });
    }
  }, []);

  if (!config) return null;

  const TriggerIcon = activePreset?.icon ?? ShieldIcon;
  const triggerLabel = activePreset
    ? t(activePreset.shortLabelKey, { defaultValue: activePreset.shortLabel })
    : t('chat.permissions.levels.custom.short', { defaultValue: 'Custom' });

  const toneClass = activePreset ? `tone-${activePreset.tone}` : 'tone-default';

  return (
    <div className="permission-selector-wrapper" ref={wrapperRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`permission-selector-trigger ${toneClass}${open ? ' is-open' : ''}`}
        onClick={() => {
          openedByKeyboardRef.current = false;
          setOpen((v) => !v);
        }}
        onKeyDown={handleTriggerKeyDown}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        title={t('chat.permissions.triggerTooltip', {
          level: triggerLabel,
          defaultValue: `Permission level: ${triggerLabel}`,
        })}
      >
        <TriggerIcon size={13} className="permission-selector-icon" />
        <span className="permission-selector-label">{triggerLabel}</span>
        <ChevronDownIcon
          size={11}
          className={`permission-selector-chevron${open ? ' open' : ''}`}
        />
      </button>

      {open && (
        <div
          id={menuId}
          ref={menuRef}
          className="permission-menu"
          role="menu"
          aria-labelledby={triggerId}
          onKeyDown={handleMenuKeyDown}
        >
          <div className="permission-menu-header">
            <span className="permission-menu-title">
              {t('chat.permissions.menuTitle', { defaultValue: 'Permission Level' })}
            </span>
          </div>

          {activeLevelId === 'custom' && (
            <div className="permission-menu-custom-note">
              {t('chat.permissions.customNote', {
                defaultValue: 'Custom config.toml policy active',
              })}
            </div>
          )}

          {PERMISSION_LEVELS.map((preset) => {
            const Icon = preset.icon;
            const isSelected = activeLevelId === preset.id;
            const label = t(preset.labelKey, { defaultValue: preset.name });
            const desc = t(preset.descKey, { defaultValue: preset.shortDescription });
            return (
              <button
                key={preset.id}
                type="button"
                role="menuitemradio"
                aria-checked={isSelected}
                className={`permission-menu-item tone-${preset.tone}${isSelected ? ' is-selected' : ''}`}
                onClick={() => handleSelect(preset)}
              >
                <span className="permission-menu-item-body">
                  <span className="permission-menu-item-heading">
                    <Icon size={13} className="permission-menu-item-icon" />
                    <span className="permission-menu-item-label">{label}</span>
                  </span>
                  <span className="permission-menu-item-desc">{desc}</span>
                </span>
                {isSelected && <CheckIcon size={14} className="permission-menu-check" />}
              </button>
            );
          })}
        </div>
      )}
    </div>
  );
});
