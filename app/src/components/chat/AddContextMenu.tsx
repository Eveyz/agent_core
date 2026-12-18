import { memo, useCallback, useId } from 'react';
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
import { useDropdownMenu } from '../../hooks/useDropdownMenu';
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
  const activeMcpCount = useSelector((state: RootState) => {
    const servers = state.settings.config?.mcp?.servers;
    if (!servers || servers.length === 0) return 0;
    let count = 0;
    for (let i = 0; i < servers.length; i++) {
      if (servers[i].enabled !== false) count++;
    }
    return count;
  });

  const {
    open,
    setOpen,
    toggle,
    wrapRef: wrapperRef,
    triggerRef,
    menuRef,
    handleTriggerKeyDown,
    handleMenuKeyDown,
  } = useDropdownMenu({ itemSelector: '[role="menuitem"]' });
  const triggerId = useId();
  const menuId = useId();

  const runAction = useCallback(
    (fn: () => void) => {
      setOpen(false);
      fn();
    },
    [setOpen],
  );

  const handleOpenMcp = useCallback(() => {
    setOpen(false);
    dispatch(setActiveTab('mcp'));
    dispatch(openSettings());
  }, [dispatch, setOpen]);

  return (
    <div className="add-context-wrapper" ref={wrapperRef}>
      <button
        id={triggerId}
        ref={triggerRef}
        type="button"
        className={`composer-icon-btn${open ? ' is-open' : ''}`}
        onClick={toggle}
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
