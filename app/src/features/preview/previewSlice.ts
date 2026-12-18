import { createSlice, createAsyncThunk, PayloadAction } from '@reduxjs/toolkit';
import {
  previewStop,
  previewRestart,
  previewSetVisibility,
  previewOpenPopout,
  PreviewDescriptor,
  PreviewEvent,
  PreviewPlacement,
} from './previewApi';

export interface PreviewState {
  byId: Record<string, PreviewDescriptor>;
  activePreviewId: string | null;
  activeWorkspaceId: string | null;
  placement: PreviewPlacement;
  panelOpen: boolean;
  logs: Record<string, string[]>;
  lastError: string | null;
}

const initialState: PreviewState = {
  byId: {},
  activePreviewId: null,
  activeWorkspaceId: null,
  placement: 'hidden',
  panelOpen: false,
  logs: {},
  lastError: null,
};

export const stopPreview = createAsyncThunk(
  'preview/stop',
  async (previewId: string) => {
    await previewStop(previewId);
    return previewId;
  },
);

export const restartPreview = createAsyncThunk(
  'preview/restart',
  async (previewId: string) => previewRestart(previewId),
);

export const hidePreviewPanel = createAsyncThunk(
  'preview/hide',
  async (previewId: string) => previewSetVisibility(previewId, 'hidden'),
);

export const showPreviewPanel = createAsyncThunk(
  'preview/show',
  async (previewId: string) => previewSetVisibility(previewId, 'split'),
);

export const openPreviewPopout = createAsyncThunk(
  'preview/openPopout',
  async (previewId: string) => {
    await previewOpenPopout(previewId);
    return previewId;
  },
);

function applyPreviewEvent(state: PreviewState, event: PreviewEvent): void {
  switch (event.type) {
    case 'status': {
      const existing = state.byId[event.preview_id];
      if (existing) {
        existing.status = event.status;
      }
      break;
    }
    case 'reload': {
      const existing = state.byId[event.preview_id];
      if (existing) {
        existing.revision = event.revision;
      }
      break;
    }
    case 'log': {
      const key = event.preview_id;
      const lines = (state.logs[key] ??= []);
      lines.push(`[${event.stream}] ${event.line}`);
      if (lines.length > 200) {
        lines.splice(0, lines.length - 200);
      }
      break;
    }
    case 'error':
      state.lastError = event.message;
      break;
    default:
      break;
  }
}

const previewSlice = createSlice({
  name: 'preview',
  initialState,
  reducers: {
    previewEventsBatch(state, action: PayloadAction<PreviewEvent[]>) {
      for (let i = 0; i < action.payload.length; i++) {
        applyPreviewEvent(state, action.payload[i]);
      }
    },
    previewOpenedFromTool(state, action: PayloadAction<PreviewDescriptor>) {
      const descriptor = action.payload;
      state.byId[descriptor.id] = descriptor;
      state.activePreviewId = descriptor.id;
      state.activeWorkspaceId = descriptor.workspace_id;
      state.placement = descriptor.placement;
      state.panelOpen = true;
      state.lastError = null;
    },
    openPreviewPanel(state) {
      state.panelOpen = true;
    },
  },
  extraReducers: (builder) => {
    builder
      .addCase(stopPreview.fulfilled, (state, action) => {
        delete state.byId[action.payload];
        delete state.logs[action.payload];
        if (state.activePreviewId === action.payload) {
          state.activePreviewId = null;
          state.placement = 'hidden';
          state.panelOpen = false;
        }
      })
      .addCase(restartPreview.fulfilled, (state, action) => {
        const descriptor = action.payload;
        state.byId[descriptor.id] = descriptor;
        state.activePreviewId = descriptor.id;
      })
      .addCase(hidePreviewPanel.fulfilled, (state, action) => {
        const descriptor = action.payload;
        state.byId[descriptor.id] = descriptor;
        state.placement = descriptor.placement;
        state.panelOpen = false;
      })
      .addCase(showPreviewPanel.fulfilled, (state, action) => {
        const descriptor = action.payload;
        state.byId[descriptor.id] = descriptor;
        state.activePreviewId = descriptor.id;
        state.placement = descriptor.placement;
        state.panelOpen = true;
        state.lastError = null;
      })
      .addCase(openPreviewPopout.fulfilled, (state, action) => {
        const id = action.payload;
        const existing = state.byId[id];
        if (existing) {
          existing.placement = 'popout';
          state.placement = 'popout';
        }
      });
  },
});

export const {
  previewEventsBatch,
  previewOpenedFromTool,
  openPreviewPanel,
} = previewSlice.actions;
export default previewSlice.reducer;

export const selectActivePreview = (state: { preview: PreviewState }) =>
  state.preview.activePreviewId ? state.preview.byId[state.preview.activePreviewId] ?? null : null;

export const selectHasPreviewSession = (state: { preview: PreviewState }) => {
  const id = state.preview.activePreviewId;
  return id ? state.preview.byId[id] != null : false;
};

export const selectPreviewPanelOpen = (state: { preview: PreviewState }) => {
  const descriptor = selectActivePreview(state);
  if (!descriptor) return false;
  return state.preview.panelOpen && descriptor.placement !== 'hidden';
};

export const selectDormantPreview = (state: { preview: PreviewState }) => {
  const descriptor = selectActivePreview(state);
  if (!descriptor) return null;
  if (state.preview.panelOpen && descriptor.placement !== 'hidden') return null;
  return descriptor;
};
