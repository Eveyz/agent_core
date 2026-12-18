import { memo, useCallback, useMemo, useId } from 'react';
import { useSelector, useStore } from 'react-redux';
import { useTranslation } from 'react-i18next';
import ShieldIcon from 'lucide-react/dist/esm/icons/shield.mjs';
import ChevronDownIcon from 'lucide-react/dist/esm/icons/chevron-down.mjs';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { useDropdownMenu } from '../../hooks/useDropdownMenu';
import { setPermissionLevel } from '../../features/settings/settingsSlice';
import {
  PERMISSION_LEVELS,
  resolveActivePermissionLevel,
  type PermissionPreset,
} from '../../features/settings/permissionLevels';

export const PermissionSelector = memo(function PermissionSelector() {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const store = useStore<RootState>();
  const hasConfig = useSelector((state: RootState) => state.settings.config !== null);
  const permMode = useSelector((state: RootState) => state.settings.config?.permissions?.mode);
  const permAutoAllowUpTo = useSelector(
    (state: RootState) => state.settings.config?.permissions?.auto_allow_up_to,
  );

  const {
    open,
    close,
    toggle,
    wrapRef: wrapperRef,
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

  const activeLevelId = useMemo(
    () => resolveActivePermissionLevel(permMode, permAutoAllowUpTo),
    [permAutoAllowUpTo, permMode],
  );

  const activePreset = useMemo(
    () => PERMISSION_LEVELS.find((lvl) => lvl.id === activeLevelId) ?? null,
    [activeLevelId],
  );

  const handleSelect = useCallback(
    (preset: PermissionPreset) => {
      close(true);
      const currentConfig = store.getState().settings.config;
      if (!currentConfig) return;
      dispatch(
        setPermissionLevel({
          mode: preset.mode,
          autoAllowUpTo: preset.auto_allow_up_to,
          currentConfig,
        }),
      );
    },
    [close, dispatch, store],
  );

  if (!hasConfig) return null;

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
        onClick={toggle}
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
