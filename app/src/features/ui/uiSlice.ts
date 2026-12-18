import { createSlice, type PayloadAction } from '@reduxjs/toolkit';

export type RightSidebarTab =
  | 'overview'
  | 'review'
  | 'plan'
  | 'walkthrough'
  | 'artifact'
  | 'preview';

export interface RightSidebarOpenRequest {
  tab?: RightSidebarTab;
  filePath?: string;
  section?: string;
  artifactPath?: string;
  artifactName?: string;
  seq: number;
}

export interface UiState {
  rightSidebarExpanded: boolean;
  rightSidebarOpenRequest: RightSidebarOpenRequest | null;
  rightSidebarSeq: number;
  composerPrefill: { text: string; seq: number } | null;
  composerPrefillSeq: number;
}

const initialState: UiState = {
  rightSidebarExpanded: false,
  rightSidebarOpenRequest: null,
  rightSidebarSeq: 0,
  composerPrefill: null,
  composerPrefillSeq: 0,
};

const uiSlice = createSlice({
  name: 'ui',
  initialState,
  reducers: {
    openRightSidebar(
      state,
      action: PayloadAction<Omit<RightSidebarOpenRequest, 'seq'> | undefined>,
    ) {
      state.rightSidebarExpanded = true;
      if (action.payload) {
        state.rightSidebarSeq += 1;
        state.rightSidebarOpenRequest = {
          ...action.payload,
          seq: state.rightSidebarSeq,
        };
      }
    },
    toggleRightSidebar(state) {
      state.rightSidebarExpanded = !state.rightSidebarExpanded;
    },
    closeRightSidebar(state) {
      state.rightSidebarExpanded = false;
    },
    clearRightSidebarOpenRequest(state) {
      state.rightSidebarOpenRequest = null;
    },
    requestComposerPrefill(state, action: PayloadAction<string>) {
      state.composerPrefillSeq += 1;
      state.composerPrefill = {
        text: action.payload,
        seq: state.composerPrefillSeq,
      };
    },
    clearComposerPrefill(state) {
      state.composerPrefill = null;
    },
  },
});

export const {
  openRightSidebar,
  toggleRightSidebar,
  closeRightSidebar,
  clearRightSidebarOpenRequest,
  requestComposerPrefill,
  clearComposerPrefill,
} = uiSlice.actions;
export default uiSlice.reducer;
