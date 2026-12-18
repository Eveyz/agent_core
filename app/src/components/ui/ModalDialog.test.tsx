// @vitest-environment jsdom
import { act, StrictMode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { Provider } from "react-redux";
import { configureStore } from "@reduxjs/toolkit";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ModalDialog } from "./ModalDialog";
import { NewAgentModal } from "./NewAgentModal";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn().mockResolvedValue([]),
}));

let container: HTMLDivElement | null = null;
let root: Root | null = null;

beforeEach(() => {
  (globalThis as Record<string, unknown>).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  if (root) {
    act(() => {
      root?.unmount();
    });
    root = null;
  }
  container?.remove();
  container = null;
});

function makePointerEvent(type: string, x: number, y: number): Event {
  const ev = new MouseEvent(type, { bubbles: true, clientX: x, clientY: y });
  return ev;
}

describe("ModalDialog", () => {
  it("portals NewAgentModal directly to document.body outside contained sidebar ancestors", async () => {
    const store = configureStore({
      reducer: {
        settings: () => ({ config: { default_model: "openai/gpt-5", providers: {} } }),
      },
    });
    const onClose = vi.fn();

    await act(async () => {
      root!.render(
        <Provider store={store}>
          <div className="sidebar-scrollable" style={{ contain: "layout style", width: "260px" }}>
            <NewAgentModal isOpen={true} onClose={onClose} editingAgent={null} />
          </div>
        </Provider>,
      );
      await Promise.resolve();
    });

    // Must NOT be trapped inside .sidebar-scrollable
    expect(container!.querySelector("dialog")).toBeNull();
    const dialog = document.body.querySelector<HTMLDialogElement>("dialog.native-modal-dialog");
    expect(dialog).not.toBeNull();
    expect(dialog!.parentElement).toBe(document.body);
    expect(dialog!.hasAttribute("open")).toBe(true);
    expect(dialog!.getAttribute("closedby")).toBe("any");
    // Native <dialog> must not carry redundant role="dialog" / aria-modal
    expect(dialog!.getAttribute("role")).toBeNull();
    expect(dialog!.getAttribute("aria-modal")).toBeNull();
    expect(dialog!.textContent).toContain("New Agent");
  });

  it("calls native showModal() / close() and guards cancel when an inner menu is open", () => {
    const originalShowModal = HTMLDialogElement.prototype.showModal;
    const originalClose = HTMLDialogElement.prototype.close;

    const showModalSpy = vi.fn(function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    });
    const closeSpy = vi.fn(function (this: HTMLDialogElement) {
      this.removeAttribute("open");
    });
    HTMLDialogElement.prototype.showModal = showModalSpy;
    HTMLDialogElement.prototype.close = closeSpy;

    try {
      const onClose = vi.fn();
      act(() => {
        root!.render(
          <ModalDialog open={true} onClose={onClose} ariaLabel="Test Modal">
            <div role="menu">
              <button type="button" role="menuitem">
                Option A
              </button>
            </div>
          </ModalDialog>,
        );
      });

      const dialog = document.body.querySelector<HTMLDialogElement>("dialog.native-modal-dialog")!;
      expect(showModalSpy).toHaveBeenCalledTimes(1);

      // Cancel while inner menu is open must NOT close the dialog
      const cancelWithMenu = new Event("cancel", { cancelable: true });
      act(() => {
        dialog.dispatchEvent(cancelWithMenu);
      });
      expect(cancelWithMenu.defaultPrevented).toBe(true);
      expect(onClose).not.toHaveBeenCalled();

      // Remove inner menu and cancel again -> should request close
      act(() => {
        root!.render(
          <ModalDialog open={true} onClose={onClose} ariaLabel="Test Modal">
            <p>Body</p>
          </ModalDialog>,
        );
      });
      const cancelWithoutMenu = new Event("cancel", { cancelable: true });
      act(() => {
        dialog.dispatchEvent(cancelWithoutMenu);
      });
      expect(cancelWithoutMenu.defaultPrevented).toBe(true);
      expect(onClose).toHaveBeenCalledTimes(1);

      act(() => {
        root!.render(<ModalDialog open={false} onClose={onClose} ariaLabel="Test Modal">Body</ModalDialog>);
      });
      expect(closeSpy).toHaveBeenCalledTimes(1);
    } finally {
      HTMLDialogElement.prototype.showModal = originalShowModal;
      HTMLDialogElement.prototype.close = originalClose;
    }
  });

  it("light-dismisses on outside pointer press+release in Safari fallback without closing on drags or inner padding clicks", () => {
    const onClose = vi.fn();
    act(() => {
      root!.render(
        <ModalDialog open={true} onClose={onClose} ariaLabel="Light Dismiss Modal">
          <p>Content</p>
        </ModalDialog>,
      );
    });

    const dialog = document.body.querySelector<HTMLDialogElement>("dialog.native-modal-dialog")!;
    vi.spyOn(dialog, "getBoundingClientRect").mockReturnValue({
      left: 300,
      right: 900,
      top: 100,
      bottom: 600,
      width: 600,
      height: 500,
      x: 300,
      y: 100,
      toJSON: () => ({}),
    });

    // Click inside dialog's own padding box -> must NOT dismiss
    act(() => {
      dialog.dispatchEvent(makePointerEvent("pointerdown", 310, 110));
      dialog.dispatchEvent(makePointerEvent("pointerup", 310, 110));
    });
    expect(onClose).not.toHaveBeenCalled();

    // Drag from inside dialog out onto backdrop -> must NOT dismiss
    act(() => {
      dialog.dispatchEvent(makePointerEvent("pointerdown", 400, 200));
      dialog.dispatchEvent(makePointerEvent("pointerup", 50, 50));
    });
    expect(onClose).not.toHaveBeenCalled();

    // Both press and release outside dialog box -> dismisses
    act(() => {
      dialog.dispatchEvent(makePointerEvent("pointerdown", 50, 50));
      dialog.dispatchEvent(makePointerEvent("pointerup", 50, 50));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("stays open under React.StrictMode when dialog.close() queues an async close event during mount", async () => {
    const originalShowModal = HTMLDialogElement.prototype.showModal;
    const originalClose = HTMLDialogElement.prototype.close;

    HTMLDialogElement.prototype.showModal = vi.fn(function (this: HTMLDialogElement) {
      this.setAttribute("open", "");
    });
    // Mirror the HTML spec: dialog.close() removes `open` and queues an async `close` event.
    HTMLDialogElement.prototype.close = vi.fn(function (this: HTMLDialogElement) {
      this.removeAttribute("open");
      queueMicrotask(() => {
        this.dispatchEvent(new Event("close"));
      });
    });

    try {
      const onClose = vi.fn();
      await act(async () => {
        root!.render(
          <StrictMode>
            <ModalDialog open={true} onClose={onClose} ariaLabel="StrictMode Modal">
              <p>Visible under StrictMode</p>
            </ModalDialog>
          </StrictMode>,
        );
        // Flush the queued async `close` event from StrictMode's simulated unmount cleanup.
        await Promise.resolve();
        await Promise.resolve();
      });

      const dialog = document.body.querySelector<HTMLDialogElement>("dialog.native-modal-dialog");
      expect(dialog).not.toBeNull();
      expect(dialog!.open).toBe(true);
      expect(onClose).not.toHaveBeenCalled();
    } finally {
      HTMLDialogElement.prototype.showModal = originalShowModal;
      HTMLDialogElement.prototype.close = originalClose;
    }
  });
});
