// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { Provider } from 'react-redux';
import { configureStore } from '@reduxjs/toolkit';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const invokeMock = vi.fn();

vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (_key: string, opts?: Record<string, unknown>) =>
      (typeof opts?.defaultValue === 'string' ? opts.defaultValue : _key),
  }),
}));

import chatReducer, {
  agentAborted,
  agentEventsBatch,
  messageQueued,
  queuedMessageEditingSet,
  runIdSet,
  userMessageSent,
} from '../../features/chat/chatSlice';
import projectReducer, {
  deleteSession,
  setActiveProject,
  setActiveSession,
} from '../../features/project/projectSlice';
import settingsReducer from '../../features/settings/settingsSlice';
import uiReducer from '../../features/ui/uiSlice';
import agentsReducer from '../../features/agents/agentSlice';
import workflowReducer from '../../features/workflow/workflowSlice';
import previewReducer from '../../features/preview/previewSlice';
import schedulesReducer from '../../features/schedules/schedulesSlice';
import { ChatInput } from './ChatInput';
import { useSendMessage } from '../../hooks/useSendMessage';

function makeStore() {
  return configureStore({
    reducer: {
      chat: chatReducer,
      project: projectReducer,
      settings: settingsReducer,
      ui: uiReducer,
      agents: agentsReducer,
      workflow: workflowReducer,
      preview: previewReducer,
      schedules: schedulesReducer,
    },
  });
}

function setNativeTextareaValue(el: HTMLTextAreaElement, value: string) {
  const proto = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value');
  proto?.set?.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
}

function ComposerHarness({
  isProcessing,
  scrollToBottom,
}: {
  isProcessing: boolean;
  scrollToBottom: (behavior?: ScrollBehavior) => void;
}) {
  const {
    handleSend,
    handleQueueMessage,
    handleSendQueuedNow,
    handleAbort,
    handleSteer,
    handleBtwQuery,
  } = useSendMessage(scrollToBottom);

  return (
    <ChatInput
      isProcessing={isProcessing}
      onSend={handleSend}
      onQueueMessage={handleQueueMessage}
      onSendQueuedNow={handleSendQueuedNow}
      onAbort={handleAbort}
      onSteer={handleSteer}
      onBtwQuery={handleBtwQuery}
      currentModel="openai/gpt-4o"
    />
  );
}

describe('Queue-first composer & QueuedMessagesTray', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    invokeMock.mockReset();
    invokeMock.mockImplementation(async (cmd: string) => {
      if (cmd === 'send_message') {
        return { run_id: 'run-next', prompt_id: 'prompt-next' };
      }
      if (cmd === 'steer_run') {
        return null;
      }
      if (cmd === 'abort_agent') {
        return null;
      }
      return [];
    });
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => {
      root.unmount();
    });
    container.remove();
  });

  it('queues by default when pressing Enter while processing and only interrupts when clicking Send Now', async () => {
    const store = makeStore();
    store.dispatch(setActiveProject('proj-1'));
    store.dispatch(setActiveSession('sess-1'));
    store.dispatch(userMessageSent({ text: 'initial', model: 'openai/gpt-4o', sessionId: 'sess-1' }));
    store.dispatch(runIdSet({ runId: 'run-1', sessionId: 'sess-1' }));

    const scrollToBottom = vi.fn();

    await act(async () => {
      root.render(
        <Provider store={store}>
          <ComposerHarness isProcessing={true} scrollToBottom={scrollToBottom} />
        </Provider>,
      );
      await Promise.resolve();
    });

    const textarea = container.querySelector<HTMLTextAreaElement>('textarea.chat-input');
    expect(textarea).not.toBeNull();
    expect(textarea!.placeholder).toContain('Queue a follow-up message');

    act(() => {
      setNativeTextareaValue(textarea!, 'follow up without interrupt');
    });

    await act(async () => {
      textarea!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await Promise.resolve();
    });

    // Must queue instead of calling steer_run or send_message!
    expect(invokeMock).not.toHaveBeenCalledWith('steer_run', expect.anything());
    expect(invokeMock).not.toHaveBeenCalledWith('send_message', expect.anything());
    expect(store.getState().chat.queuedMessages['sess-1']).toHaveLength(1);
    expect(store.getState().chat.queuedMessages['sess-1'][0].text).toBe('follow up without interrupt');
    expect(textarea!.value).toBe('');

    // QueuedMessagesTray renders above the composer with count badge and subtitle.
    const tray = container.querySelector<HTMLDetailsElement>('details.queued-messages-tray');
    expect(tray).not.toBeNull();
    expect(tray!.open).toBe(true);
    expect(tray!.querySelector('.queued-tray-count')?.textContent).toBe('1');
    expect(tray!.querySelector('.queued-tray-subtitle')?.textContent).toBe(
      'Sends after agent finishes working',
    );
    expect(tray!.querySelector('.queued-item-text')?.textContent).toBe(
      'follow up without interrupt',
    );

    // Explicitly clicking the Send Now (→) button triggers steer_run immediately.
    const sendNowBtn = tray!.querySelector<HTMLButtonElement>('.queued-item-btn-send');
    expect(sendNowBtn).not.toBeNull();

    await act(async () => {
      sendNowBtn!.click();
      await Promise.resolve();
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'steer_run',
      expect.objectContaining({
        runId: 'run-1',
        message: 'follow up without interrupt',
      }),
    );
    expect(store.getState().chat.queuedMessages['sess-1']).toHaveLength(0);
    expect(container.querySelector('details.queued-messages-tray')).toBeNull();
  });

  it('supports inline editing (Enter saves, Esc cancels without aborting) and deleting queued items', async () => {
    const store = makeStore();
    store.dispatch(setActiveProject('proj-1'));
    store.dispatch(setActiveSession('sess-1'));
    store.dispatch(userMessageSent({ text: 'initial', model: 'openai/gpt-4o', sessionId: 'sess-1' }));
    store.dispatch(runIdSet({ runId: 'run-1', sessionId: 'sess-1' }));
    store.dispatch(messageQueued({ sessionId: 'sess-1', id: 'q-1', text: 'first draft' }));
    store.dispatch(messageQueued({ sessionId: 'sess-1', id: 'q-2', text: 'second draft' }));

    const scrollToBottom = vi.fn();
    await act(async () => {
      root.render(
        <Provider store={store}>
          <ComposerHarness isProcessing={true} scrollToBottom={scrollToBottom} />
        </Provider>,
      );
      await Promise.resolve();
    });

    const editBtns = container.querySelectorAll<HTMLButtonElement>(
      'button[aria-label^="Edit queued message"]',
    );
    expect(editBtns).toHaveLength(2);

    // Enter edit mode on first item.
    await act(async () => {
      editBtns[0].click();
      await Promise.resolve();
    });

    const editInput = container.querySelector<HTMLTextAreaElement>('textarea.queued-item-edit-input');
    expect(editInput).not.toBeNull();
    expect(editInput!.value).toBe('first draft');

    // Escape cancels edit and marks event defaultPrevented so global Esc abort ignores it.
    let escEvent!: KeyboardEvent;
    await act(async () => {
      escEvent = new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      editInput!.dispatchEvent(escEvent);
      await Promise.resolve();
    });
    expect(escEvent.defaultPrevented).toBe(true);
    expect(store.getState().chat.editingQueuedMessageId?.['sess-1']).toBeNull();
    expect(store.getState().chat.queuedMessages['sess-1'][0].text).toBe('first draft');

    // Re-open edit, update text, press Enter to save.
    const editBtnAgain = container.querySelector<HTMLButtonElement>(
      'button[aria-label^="Edit queued message"]',
    );
    await act(async () => {
      editBtnAgain!.click();
      await Promise.resolve();
    });
    const editInput2 = container.querySelector<HTMLTextAreaElement>('textarea.queued-item-edit-input');
    act(() => {
      setNativeTextareaValue(editInput2!, 'refined prompt');
    });
    await act(async () => {
      editInput2!.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      await Promise.resolve();
    });
    expect(store.getState().chat.queuedMessages['sess-1'][0].text).toBe('refined prompt');

    // Delete second queued item.
    const deleteBtns = container.querySelectorAll<HTMLButtonElement>('.queued-item-btn-delete');
    expect(deleteBtns).toHaveLength(2);
    await act(async () => {
      deleteBtns[1].click();
      await Promise.resolve();
    });
    expect(store.getState().chat.queuedMessages['sess-1']).toHaveLength(1);
    expect(store.getState().chat.queuedMessages['sess-1'][0].id).toBe('q-1');
  });

  it('auto-sends the next queued message FIFO on clean run_completed, but NOT on abort or while editing head', async () => {
    const store = makeStore();
    store.dispatch(setActiveProject('proj-1'));
    store.dispatch(setActiveSession('sess-1'));
    store.dispatch(userMessageSent({ text: 'turn 1', model: 'openai/gpt-4o', sessionId: 'sess-1' }));
    store.dispatch(runIdSet({ runId: 'run-1', sessionId: 'sess-1' }));
    store.dispatch(messageQueued({ sessionId: 'sess-1', id: 'q-1', text: 'turn 2 queued' }));
    store.dispatch(messageQueued({ sessionId: 'sess-1', id: 'q-2', text: 'turn 3 queued' }));

    const scrollToBottom = vi.fn();
    await act(async () => {
      root.render(
        <Provider store={store}>
          <ComposerHarness isProcessing={true} scrollToBottom={scrollToBottom} />
        </Provider>,
      );
      await Promise.resolve();
    });

    // 1. Clean run_completed drains q-1 automatically.
    await act(async () => {
      store.dispatch(
        agentEventsBatch([
          { event: 'state_changed', run_id: 'run-1', session_id: 'sess-1', to: 'completed' },
          { event: 'run_completed', run_id: 'run-1', session_id: 'sess-1', final_text: 'done 1' },
        ]),
      );
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(invokeMock).toHaveBeenCalledWith(
      'send_message',
      expect.objectContaining({
        sessionId: 'sess-1',
        message: 'turn 2 queued',
      }),
    );
    expect(store.getState().chat.queuedMessages['sess-1'].map((m) => m.id)).toEqual(['q-2']);

    // 2. Manual abort / run_cancelled does NOT auto-drain q-2.
    invokeMock.mockClear();
    await act(async () => {
      store.dispatch(agentAborted({ sessionId: 'sess-1' }));
      store.dispatch(
        agentEventsBatch([
          { event: 'run_cancelled', run_id: 'run-next', session_id: 'sess-1', reason: 'cancelled' },
        ]),
      );
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(invokeMock).not.toHaveBeenCalledWith('send_message', expect.anything());
    expect(store.getState().chat.queuedMessages['sess-1'].map((m) => m.id)).toEqual(['q-2']);

    // 3. While q-2 is being edited, a clean run_completed skips auto-drain so user edit is safe.
    store.dispatch(userMessageSent({ text: 'manual turn', model: 'openai/gpt-4o', sessionId: 'sess-1' }));
    store.dispatch(runIdSet({ runId: 'run-3', sessionId: 'sess-1' }));
    store.dispatch(queuedMessageEditingSet({ sessionId: 'sess-1', id: 'q-2' }));
    invokeMock.mockClear();

    await act(async () => {
      store.dispatch(
        agentEventsBatch([
          { event: 'run_completed', run_id: 'run-3', session_id: 'sess-1', final_text: 'done 3' },
        ]),
      );
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(invokeMock).not.toHaveBeenCalledWith('send_message', expect.anything());
    expect(store.getState().chat.queuedMessages['sess-1'].map((m) => m.id)).toEqual(['q-2']);
  });

  it('falls back to send_message if steer_run fails because the run already terminated, and revokes blob URLs on delete', async () => {
    const revokeSpy = vi.fn();
    const origRevoke = URL.revokeObjectURL;
    URL.revokeObjectURL = revokeSpy;

    try {
      const store = makeStore();
      store.dispatch(setActiveProject('proj-1'));
      store.dispatch(setActiveSession('sess-1'));
      store.dispatch(userMessageSent({ text: 'turn 1', model: 'openai/gpt-4o', sessionId: 'sess-1' }));
      store.dispatch(runIdSet({ runId: 'run-1', sessionId: 'sess-1' }));
      store.dispatch(messageQueued({ sessionId: 'sess-1', id: 'q-1', text: 'race steer' }));

      invokeMock.mockImplementation(async (cmd: string) => {
        if (cmd === 'steer_run') {
          throw new Error("run 'run-1' is already terminal");
        }
        if (cmd === 'send_message') {
          return { run_id: 'run-2', prompt_id: 'prompt-2' };
        }
        return null;
      });

      const scrollToBottom = vi.fn();
      await act(async () => {
        root.render(
          <Provider store={store}>
            <ComposerHarness isProcessing={true} scrollToBottom={scrollToBottom} />
          </Provider>,
        );
        await Promise.resolve();
      });

      const sendNowBtn = container.querySelector<HTMLButtonElement>('.queued-item-btn-send');
      await act(async () => {
        sendNowBtn!.click();
        await Promise.resolve();
        await Promise.resolve();
      });

      expect(invokeMock).toHaveBeenCalledWith('steer_run', expect.anything());
      expect(invokeMock).toHaveBeenCalledWith(
        'send_message',
        expect.objectContaining({ message: 'race steer', sessionId: 'sess-1' }),
      );

      // Session deletion revokes blob URLs on queued images and purges queue.
      store.dispatch(
        messageQueued({
          sessionId: 'sess-1',
          id: 'q-img',
          text: 'with pic',
          images: [
            {
              id: 'img-1',
              mimeType: 'image/png',
              previewUrl: 'blob:http://localhost/queued-img-1',
              dataBase64: 'AAAA',
            },
          ],
        }),
      );
      store.dispatch(
        deleteSession.fulfilled({ sessionId: 'sess-1', projectId: 'proj-1' }, 'req-1', {
          sessionId: 'sess-1',
          projectId: 'proj-1',
        }),
      );
      expect(revokeSpy).toHaveBeenCalledWith('blob:http://localhost/queued-img-1');
      expect(store.getState().chat.queuedMessages['sess-1']).toBeUndefined();
    } finally {
      URL.revokeObjectURL = origRevoke;
    }
  });
});
