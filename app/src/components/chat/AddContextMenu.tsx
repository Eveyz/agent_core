import { memo, useState, useCallback, useRef, useEffect, useId, useMemo } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import PlusIcon from 'lucide-react/dist/esm/icons/plus.mjs';
import PaperclipIcon from 'lucide-react/dist/esm/icons/paperclip.mjs';
import ImageIcon from 'lucide-react/dist/esm/icons/image.mjs';
import FolderIcon from 'lucide-react/dist/esm/icons/folder.mjs';
import AtSignIcon from 'lucide-react/dist/esm/icons/at-sign.mjs';
import SquareSlashIcon from 'lucide-react/dist/esm/icons/square-slash.mjs';
import PlugIcon from 'lucide-react/dist/esm/icons/plug.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { openSettings, setActiveTab } from '../../features/settings/settingsSlice';

export interface AddContextMenuProps {
  onPickFiles: () => void;
  onPickImages: () => void;
  onPickFolder: () => void;
  onInsertMention: () => void;
  onInsertAction: () => void;
}

export const AddContextMenu = memo(function AddContextMenu({
  onPickFiles,
  onPickImages,
  onPickFolder,
  onInsertMention,
  onInsertAction,
}: AddContextMenuProps) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const mcpServers = useSelector((state: RootState) => state.settings.config?.mcp?.servers ?? []);

  const [open, setOpen] = useState(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const openedByKeyboardRef = useRef(false);
  const triggerId = useId();
  const menuId = useId();

  const activeMcpCount = useMemo(
    () => mcpServers.filter((s) => s.enabled !== false).length,
    [mcpServers],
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

  // Move focus to first menuitem only on keyboard open.
  useEffect(() => {
    if (!open || !openedByKeyboardRef.current) return;
    openedByKeyboardRef.current = false;
    requestAnimationFrame(() => {
      menuRef.current?.querySelector<HTMLButtonElement>('[role="menuitem"]')?.focus({
        preventScroll: true,
      });
    });
  }, [open]);

  const runAction = useCallback((fn: () => void) => {
    setOpen(false);
    fn();
  }, []);

  const handleOpenMcp = useCallback(() => {
    setOpen(false);
    dispatch(setActiveTab('mcp'));
    dispatch(openSettings());
  }, [dispatch]);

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
      menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [],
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

  return (
    <div className="add-context-wrapper" ref={wrapperRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`composer-icon-btn${open ? ' is-open' : ''}`}
        onClick={() => {
          openedByKeyboardRef.current = false;
          setOpen((v) => !v);
        }}
        onKeyDown={handleTriggerKeyDown}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        aria-label={t('chat.addContext.title', { defaultValue: 'Add Context' })}
        title={t('chat.addContext.title', { defaultValue: 'Add Context' })}
      >
        <PlusIcon size={16} />
      </button>

      {open && (
        <div
          id={menuId}
          ref={menuRef}
          className="add-context-menu"
          role="menu"
          aria-labelledby={triggerId}
          onKeyDown={handleMenuKeyDown}
        >
          <div className="add-context-header">
            {t('chat.addContext.title', { defaultValue: 'Add Context' })}
          </div>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={() => runAction(onPickFiles)}
          >
            <PaperclipIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.files', { defaultValue: 'Files' })}
            </span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={() => runAction(onPickImages)}
          >
            <ImageIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.images', { defaultValue: 'Images' })}
            </span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={() => runAction(onPickFolder)}
          >
            <FolderIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.folder', { defaultValue: 'Folder' })}
            </span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={() => runAction(onInsertMention)}
          >
            <AtSignIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.mentions', { defaultValue: 'Mentions' })}
            </span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={() => runAction(onInsertAction)}
          >
            <SquareSlashIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.actions', { defaultValue: 'Actions' })}
            </span>
          </button>

          <button
            type="button"
            role="menuitem"
            className="add-context-item"
            onClick={handleOpenMcp}
          >
            <PlugIcon size={15} className="add-context-item-icon" />
            <span className="add-context-item-label">
              {t('chat.addContext.mcp', { defaultValue: 'MCP' })}
            </span>
            {activeMcpCount === 0 ? (
              <span className="add-context-item-cta">
                {t('chat.addContext.setUp', { defaultValue: 'Set up' })}
              </span>
            ) : (
              <span className="add-context-item-meta">{activeMcpCount}</span>
            )}
          </button>
        </div>
      )}
    </div>
  );
});
