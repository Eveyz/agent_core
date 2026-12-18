import { describe, expect, it } from 'vitest';
import previewReducer, {
  previewEventsBatch,
  previewOpenedFromTool,
  stopPreview,
} from './previewSlice';

describe('previewSlice', () => {
  it('tracks reload revisions and batches log lines from preview events', () => {
    const initial = previewReducer(undefined, { type: 'init' });
    const withPreview = previewReducer(
      {
        ...initial,
        byId: {
          'abc': {
            id: 'abc',
            workspace_id: 'ws1',
            mode: 'static',
            url: 'http://127.0.0.1:1/p/token/',
            status: 'ready',
            revision: 0,
            placement: 'split',
          },
        },
        activePreviewId: 'abc',
      },
      previewEventsBatch([
        {
          v: 1,
          type: 'reload',
          preview_id: 'abc',
          revision: 3,
          paths: ['index.html'],
        },
        {
          v: 1,
          type: 'log',
          preview_id: 'abc',
          stream: 'stdout',
          line: 'ready in 120ms',
        },
      ]),
    );
    expect(withPreview.byId.abc?.revision).toBe(3);
    expect(withPreview.logs.abc).toEqual(['[stdout] ready in 120ms']);

    const stopped = previewReducer(withPreview, stopPreview.fulfilled('abc', 'req-1', 'abc'));
    expect(stopped.activePreviewId).toBeNull();
    expect(stopped.logs.abc).toBeUndefined();
  });

  it('opens panel when agent preview tool returns a descriptor', () => {
    const state = previewReducer(
      previewReducer(undefined, { type: 'init' }),
      previewOpenedFromTool({
        id: 'abc',
        workspace_id: 'ws1',
        mode: 'static',
        url: 'http://127.0.0.1:1/p/token/',
        status: 'starting',
        revision: 0,
        placement: 'split',
        entrypoint: 'index.html',
      }),
    );
    expect(state.panelOpen).toBe(true);
    expect(state.activePreviewId).toBe('abc');
    expect(state.byId.abc?.entrypoint).toBe('index.html');
  });
});
