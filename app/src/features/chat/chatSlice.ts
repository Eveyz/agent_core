import { createSlice, createAsyncThunk, PayloadAction } from '@reduxjs/toolkit';
import { invoke } from '@tauri-apps/api/core';
import { resolveSkillScope, type SkillScopeProjectState } from './skillScope';
import {
  resumeSession,
  fetchOlderPrompts,
  deleteSession,
  setActiveSession,
} from '../project/projectSlice';
import { clearSessionDraft } from '../../hooks/useSessionDraft';
import { clearRunBookkeeping, clearSessionThinkBuffers } from './streamBookkeeping';
import { liveStreamStore } from './liveStreamStore';

import type {
  TurnBlock, SubagentEntry, ChatState, ChatEntry, FrontendMessage, FrontendPrompt,
  TodoItem, ParkedPlan, PlanDetail, QueuedMessage,
} from './types';
import type {
  PendingImage,
  AgentMentionPayload,
  WorkflowMentionPayload,
} from '../../components/chat/imageAttachments';
import { processSingleEvent, stopDanglingSubagents, clearRecoverableNotices } from './eventHandlers';
import { hydrateSubagentsFromBlocks } from './hydrateSubagents';
import { canonicalBlocks } from './canonicalBlocks';

// ── Re-export public chat types and selectors ──────────────────────
export {
  selectEntryIds, selectEntryById, selectSubagentById, selectStructureRevision,
  selectPendingApprovalCount, selectHasActivePendingApproval,
  selectPendingApprovals,
  selectHasActivePendingClarification, selectActivePendingClarification,
  pendingClarificationEqual, selectPendingSteerCount,
  selectActiveQueuedMessages, selectActiveEditingQueuedId,
  selectViewingSubagentPath, selectActiveBtwEntries,
  selectIsResumingActive,
} from './selectors';
export type {
  TodoItem, ParkedPlan, TurnBlock, SubagentBlock, SubagentEntry, ChatEntry,
  ChatState, RunState, RunEventPayload, RunEventType, SteerMessage, QueuedMessage,
  ClarificationQuestion, ClarificationOption, ClarificationAnswers,
} from './types';

// ── Helper ──────────────────────────────────────────────────────────

function ensureSession(state: ChatState, sessionId: string) {
  if (state.entries[sessionId] === undefined) state.entries[sessionId] = [];
  if (state.subagents[sessionId] === undefined) state.subagents[sessionId] = {};
  if (state.processing[sessionId] === undefined) state.processing[sessionId] = false;
  if (state.runId[sessionId] === undefined) state.runId[sessionId] = null;
  if (state.lastRunId[sessionId] === undefined) state.lastRunId[sessionId] = null;
  if (state.runState[sessionId] === undefined) state.runState[sessionId] = null;
  if (state.contextUsageRevision[sessionId] === undefined) state.contextUsageRevision[sessionId] = 0;
  if (state.todo[sessionId] === undefined) state.todo[sessionId] = [];
  if (state.parkedPlans[sessionId] === undefined) state.parkedPlans[sessionId] = [];
  if (state.plans[sessionId] === undefined) state.plans[sessionId] = [];
  if (state.activePlanId[sessionId] === undefined) state.activePlanId[sessionId] = null;
  if (state.activePlanTitle[sessionId] === undefined) state.activePlanTitle[sessionId] = null;
  if (state.steerQueue[sessionId] === undefined) state.steerQueue[sessionId] = [];
  if ((state.queuedMessages ??= {})[sessionId] === undefined) state.queuedMessages[sessionId] = [];
  if ((state.editingQueuedMessageId ??= {})[sessionId] === undefined) state.editingQueuedMessageId[sessionId] = null;
  if ((state.completedRunNonce ??= {})[sessionId] === undefined) state.completedRunNonce[sessionId] = 0;
  if ((state.terminalRunNonce ??= {})[sessionId] === undefined) state.terminalRunNonce[sessionId] = 0;
  if (state.allPrompts[sessionId] === undefined) state.allPrompts[sessionId] = [];
  if ((state.promptHeaders ??= {})[sessionId] === undefined) state.promptHeaders[sessionId] = [];
  if ((state.hasMorePrompts ??= {})[sessionId] === undefined) state.hasMorePrompts[sessionId] = false;
  if ((state.oldestTurnIndex ??= {})[sessionId] === undefined) state.oldestTurnIndex[sessionId] = null;
  if ((state.loadingOlderPrompts ??= {})[sessionId] === undefined) state.loadingOlderPrompts[sessionId] = false;
  if (state.visiblePromptsCount[sessionId] === undefined) state.visiblePromptsCount[sessionId] = 1;
  if ((state.structureRevision ??= {})[sessionId] === undefined) state.structureRevision[sessionId] = 0;
  if (state._resumedFromBackend[sessionId] === undefined) state._resumedFromBackend[sessionId] = false;
  if (state.goal[sessionId] === undefined) state.goal[sessionId] = null;
  if (state.goalCompleted[sessionId] === undefined) state.goalCompleted[sessionId] = false;
  if (state.viewingSubagentPath[sessionId] === undefined) state.viewingSubagentPath[sessionId] = [];
  if (state.btwEntries[sessionId] === undefined) state.btwEntries[sessionId] = [];
  if (state.isResuming[sessionId] === undefined) state.isResuming[sessionId] = false;
  if (state._pendingTurnId[sessionId] === undefined) state._pendingTurnId[sessionId] = undefined;
}

function bumpStructure(state: ChatState, sessionId: string) {
  ensureSession(state, sessionId);
  state.structureRevision![sessionId] = (state.structureRevision![sessionId] ?? 0) + 1;
}

const PERSISTED_STEER_MARKER = '[USER STEER MID-RUN]';

/** Recover the user-visible text from the framing stored in model context. */
function persistedSteerText(content: string): string | null {
  if (!content.startsWith(PERSISTED_STEER_MARKER)) return null;
  const framedBody = content.slice(PERSISTED_STEER_MARKER.length).trimStart();
  const instructionBoundary = framedBody.indexOf('\n\n');
  return (instructionBoundary >= 0
    ? framedBody.slice(instructionBoundary + 2)
    : framedBody
  ).trim();
}

// ── Initial state ────────────────────────────────────────────────────

const initialState: ChatState = {
  entries: {},
  processing: {},
  subagents: {},
  runId: {},
  lastRunId: {},
  runState: {},
  contextUsageRevision: {},
  todo: {},
  parkedPlans: {},
  plans: {},
  activePlanId: {},
  activePlanTitle: {},
  steerQueue: {},
  queuedMessages: {},
  editingQueuedMessageId: {},
  completedRunNonce: {},
  terminalRunNonce: {},
  allPrompts: {},
  promptHeaders: {},
  hasMorePrompts: {},
  oldestTurnIndex: {},
  loadingOlderPrompts: {},
  visiblePromptsCount: {},
  structureRevision: {},
  _resumedFromBackend: {},
  goal: {},
  goalCompleted: {},
  viewingSubagentPath: {},
  btwEntries: {},
  isResuming: {},
  _pendingTurnId: {},
  runIdToSessionId: {},
  lastSeqByRun: {},
  skillsCache: null,
  resyncingByRun: {},
  pendingGapByRun: {},
};

const MAX_CACHED_SESSIONS = 6;

function revokeBlobUrlsInEntries(entries?: ChatEntry[]): void {
  if (!entries || typeof URL === 'undefined' || typeof URL.revokeObjectURL !== 'function') return;
  for (const entry of entries) {
    if (entry.type !== 'user' || !entry.images) continue;
    for (const img of entry.images) {
      if (img.previewUrl && img.previewUrl.startsWith('blob:')) {
        try {
          URL.revokeObjectURL(img.previewUrl);
        } catch {
          // ignore
        }
      }
    }
  }
}

function revokeBlobUrlsInPendingImages(images?: PendingImage[]): void {
  if (!images || typeof URL === 'undefined' || typeof URL.revokeObjectURL !== 'function') return;
  for (const img of images) {
    if (img.previewUrl && img.previewUrl.startsWith('blob:')) {
      try {
        URL.revokeObjectURL(img.previewUrl);
      } catch {
        // ignore
      }
    }
  }
}

function purgeSessionData(state: ChatState, sessionId: string, clearRuns: boolean): void {
  revokeBlobUrlsInEntries(state.entries[sessionId]);
  if (state.queuedMessages?.[sessionId]) {
    for (const qm of state.queuedMessages[sessionId]) {
      revokeBlobUrlsInPendingImages(qm.images);
    }
  }
  clearSessionThinkBuffers(sessionId);
  liveStreamStore.clearSession(sessionId);
  delete state.entries[sessionId];
  delete state.processing[sessionId];
  delete state.subagents[sessionId];
  delete state.runId[sessionId];
  delete state.lastRunId[sessionId];
  delete state.runState[sessionId];
  delete state.contextUsageRevision[sessionId];
  delete state.todo[sessionId];
  delete state.parkedPlans[sessionId];
  delete state.plans[sessionId];
  delete state.activePlanId[sessionId];
  delete state.activePlanTitle[sessionId];
  delete state.steerQueue[sessionId];
  if (state.queuedMessages) delete state.queuedMessages[sessionId];
  if (state.editingQueuedMessageId) delete state.editingQueuedMessageId[sessionId];
  if (state.completedRunNonce) delete state.completedRunNonce[sessionId];
  if (state.terminalRunNonce) delete state.terminalRunNonce[sessionId];
  delete state.allPrompts[sessionId];
  if (state.promptHeaders) delete state.promptHeaders[sessionId];
  if (state.hasMorePrompts) delete state.hasMorePrompts[sessionId];
  if (state.oldestTurnIndex) delete state.oldestTurnIndex[sessionId];
  if (state.loadingOlderPrompts) delete state.loadingOlderPrompts[sessionId];
  delete state.visiblePromptsCount[sessionId];
  if (state.structureRevision) delete state.structureRevision[sessionId];
  delete state._resumedFromBackend[sessionId];
  delete state.goal[sessionId];
  delete state.goalCompleted[sessionId];
  delete state.viewingSubagentPath[sessionId];
  delete state.btwEntries[sessionId];
  delete state.isResuming[sessionId];
  delete state._pendingTurnId[sessionId];
  if (state._sessionLruOrder) {
    let idx = state._sessionLruOrder.indexOf(sessionId);
    while (idx !== -1) {
      state._sessionLruOrder.splice(idx, 1);
      idx = state._sessionLruOrder.indexOf(sessionId);
    }
  }
  if (clearRuns) {
    for (const [runId, mappedSid] of Object.entries(state.runIdToSessionId)) {
      if (mappedSid !== sessionId) continue;
      clearRunBookkeeping(runId);
      liveStreamStore.clearRunTracking(runId);
      delete state.runIdToSessionId[runId];
      delete state.lastSeqByRun[runId];
      delete state.resyncingByRun[runId];
      delete state.pendingGapByRun[runId];
    }
  }
}

function touchSessionLru(state: ChatState, activeSessionId: string): void {
  const order = (state._sessionLruOrder ??= []);
  const idx = order.indexOf(activeSessionId);
  if (idx !== -1) order.splice(idx, 1);
  order.push(activeSessionId);

  // Evict oldest idle sessions beyond MAX_CACHED_SESSIONS so multi-session usage
  // keeps JS heap strictly bounded. Backend DB remains the source of truth.
  let scan = 0;
  while (
    state._sessionLruOrder &&
    state._sessionLruOrder.length > MAX_CACHED_SESSIONS &&
    scan < state._sessionLruOrder.length - 1
  ) {
    const candidate = state._sessionLruOrder[scan];
    if (
      candidate === activeSessionId ||
      state.processing[candidate] ||
      state.isResuming[candidate] ||
      (state.queuedMessages?.[candidate]?.length ?? 0) > 0
    ) {
      scan++;
      continue;
    }
    const prevLen = state._sessionLruOrder.length;
    // Since candidate is not processing, its completed runs can also be reclaimed.
    purgeSessionData(state, candidate, true);
    if (!state._sessionLruOrder || state._sessionLruOrder.length >= prevLen) {
      scan++;
    }
  }
}

// ── Resync thunk ─────────────────────────────────────────────────────

export const resyncRun = createAsyncThunk<
  void,
  { runId: string; fromSeq: number }
>('chat/resyncRun', async ({ runId, fromSeq }, { dispatch, getState }) => {
  const state = getState() as { chat: ChatState };
  if (state.chat.resyncingByRun[runId]) return;
  dispatch(setResyncing({ runId, value: true }));
  try {
    const lines = await invoke<string[]>('replay_since', { runId, fromSeq });
    const parsed: Record<string, unknown>[] = [];
    for (const line of lines) {
      try {
        parsed.push(JSON.parse(line));
      } catch {
        continue;
      }
    }
    if (parsed.length > 0) {
      dispatch(agentEventsBatch(parsed));
    }
  } catch (e) {
    console.error('[resyncRun] failed to replay events:', e);
  } finally {
    dispatch(setResyncing({ runId, value: false }));
  }
});

// ── Skills thunk ───────────────────────────────────────────────────────

const skillsFetchInFlight = new Set<string>();

export const fetchSkills = createAsyncThunk(
  'chat/fetchSkills',
  async (arg: { force?: boolean } | undefined, { getState, dispatch }) => {
    const force = arg?.force === true;
    const state = getState() as { chat: ChatState; project?: SkillScopeProjectState };
    const { sessionId, workspace, scopeKey } = resolveSkillScope(state.project);
    const cached = state.chat.skillsCache;
    if (
      !force
      && cached
      && cached.scopeKey === scopeKey
      && Date.now() - cached.loadedAt < 25000
    ) {
      return cached.skills;
    }
    skillsFetchInFlight.add(scopeKey);
    try {
      const skills = await invoke<import('./types').SkillManifest[]>('get_skills', {
        sessionId,
        workspace,
        force,
      });
      dispatch(cacheSkills({ skills, scopeKey }));
      return skills;
    } finally {
      skillsFetchInFlight.delete(scopeKey);
    }
  },
  {
    condition: (arg, { getState }) => {
      if (arg?.force === true) return true;
      const state = getState() as { chat: ChatState; project?: SkillScopeProjectState };
      const { scopeKey } = resolveSkillScope(state.project);
      if (skillsFetchInFlight.has(scopeKey)) return false;
      const cached = state.chat.skillsCache;
      if (cached && cached.scopeKey === scopeKey && Date.now() - cached.loadedAt < 25000) {
        return false;
      }
      return true;
    },
  },
);

export const invalidateSkillsCache = createAsyncThunk(
  'chat/invalidateSkillsCache',
  async () => {
    await invoke('invalidate_skills_cache');
  }
);

// ── rebuildEntries ────────────────────────────────────────────────────

function rebuildEntries(state: ChatState, sessionId: string) {
  const prompts = state.allPrompts[sessionId];
  if (!prompts || prompts.length === 0) {
    state.entries[sessionId] = state.entries[sessionId] ?? [];
    return;
  }

  // 1. Rebuild prompt status map by turn_index for zombie detection.
  const promptStatusByTurn = new Map<number, string>();
  for (const p of prompts) {
    promptStatusByTurn.set(p.turn_index, p.status);
  }

  // 2. Hydrate subagents from prompts into `state.subagents[sessionId]` WITHOUT
  //    wiping live subagents that belong to an active/recent turn not yet
  //    mirrored into `allPrompts` (fixes live subagent loss on `loadMorePrompts`).
  state.subagents[sessionId] ??= {};
  for (const prompt of prompts) {
    for (const msg of prompt.messages) {
      if (msg.role === 'assistant' && msg.metadata && msg.metadata.subagents) {
        const subMap = msg.metadata.subagents as Record<string, SubagentEntry>;
        for (const [subId, subEntry] of Object.entries(subMap)) {
          if (!state.subagents[sessionId][subId]) {
            state.subagents[sessionId][subId] = subEntry;
          }
        }
      }
    }
  }

  // 3. Get the visible prompts slice (last visiblePromptsCount prompts)
  const count = state.visiblePromptsCount[sessionId];
  const startIdx = Math.max(0, prompts.length - count);
  const visiblePrompts = prompts.slice(startIdx);

  const newEntries: ChatEntry[] = [];

  for (const prompt of visiblePrompts) {
    const userMessageCount = prompt.messages.filter((message) => message.role === 'user').length;

    // A mid-run steer is a real user message in the canonical transcript. The
    // backend can keep it under the lifecycle prompt that was already running,
    // so one persisted prompt may contain several user boundaries. Preserve
    // those boundaries instead of flattening all work into one turn.
    if (userMessageCount > 1) {
      const segments: { user: FrontendMessage; messages: FrontendMessage[] }[] = [];
      let currentSegment: { user: FrontendMessage; messages: FrontendMessage[] } | undefined;
      for (const message of prompt.messages) {
        if (message.role === 'user') {
          if (currentSegment) segments.push(currentSegment);
          currentSegment = { user: message, messages: [] };
        } else if (currentSegment) {
          currentSegment.messages.push(message);
        }
      }
      if (currentSegment) segments.push(currentSegment);

      let promptStartTime: number | undefined;
      if (prompt.started_at) {
        const parsed = new Date(prompt.started_at).getTime();
        if (!isNaN(parsed)) promptStartTime = parsed;
      }
      let promptEndTime: number | undefined;
      if (prompt.ended_at) {
        const parsed = new Date(prompt.ended_at).getTime();
        if (!isNaN(parsed)) promptEndTime = parsed;
      }
      const isCompletedStatus =
        prompt.status === 'completed' ||
        prompt.status === 'cancelled' ||
        prompt.status === 'failed' ||
        prompt.status === 'interrupted';
      if (isCompletedStatus && !promptEndTime) {
        promptEndTime = promptStartTime ? promptStartTime + 5000 : Date.now();
      }

      for (const [segmentIndex, segment] of segments.entries()) {
        const restoredSteerText = persistedSteerText(segment.user.content || '');
        const isSteer = restoredSteerText !== null;
        const metaImages = segment.user.metadata?._images as
          | { path?: string; mime_type?: string; url?: string; sha256?: string; previewUrl?: string }[]
          | undefined;
        const rawImages = metaImages ?? segment.user.images?.map((img) => ({
          path: img.path,
          mime_type: img.mime_type,
          url: img.url,
          sha256: img.sha256,
          previewUrl: undefined as string | undefined,
        }));
        const images = rawImages?.map((img, imageIndex) => ({
          id: `${prompt.id}-${segmentIndex}-img-${imageIndex}`,
          previewUrl: img.previewUrl ?? '',
          mimeType: img.mime_type ?? 'image/png',
          path: img.path,
          url: img.url,
          sha256: img.sha256,
        })).filter((img) => img.previewUrl || img.path || img.url);

        newEntries.push({
          id: isSteer
            ? `steer-restored-${prompt.id}-${segmentIndex}`
            : segmentIndex === 0
              ? `user-${prompt.id}`
              : `user-${prompt.id}-${segmentIndex}`,
          type: 'user',
          promptId: prompt.id,
          text: restoredSteerText ?? segment.user.content ?? '',
          model: prompt.model,
          images: images?.length ? images : undefined,
          isSteer: isSteer || undefined,
          steerId: isSteer ? `restored-${prompt.id}-${segmentIndex}` : undefined,
          steerStatus: isSteer ? 'injected' : undefined,
        });

        const segmentAssistant = segment.messages.find((message) => message.role === 'assistant');
        const segmentMetadata = segmentAssistant?.metadata;
        let segmentCacheHitRate: number | undefined = undefined;
        let segmentTokensPerSec: number | undefined = undefined;
        let segmentOutputTokens: number | undefined = undefined;
        let segmentGenerationMs: number | undefined = undefined;
        for (let i = segment.messages.length - 1; i >= 0; i--) {
          const msg = segment.messages[i];
          if (msg.role !== 'assistant') continue;
          if (segmentCacheHitRate === undefined && typeof msg.metadata?.cacheHitRate === 'number' && msg.metadata.cacheHitRate >= 0) {
            segmentCacheHitRate = msg.metadata.cacheHitRate;
          }
          if (segmentTokensPerSec === undefined && typeof msg.metadata?.tokensPerSec === 'number' && msg.metadata.tokensPerSec > 0) {
            segmentTokensPerSec = msg.metadata.tokensPerSec;
            if (typeof msg.metadata?.outputTokens === 'number') {
              segmentOutputTokens = msg.metadata.outputTokens;
            }
            if (typeof msg.metadata?.generationMs === 'number') {
              segmentGenerationMs = msg.metadata.generationMs;
            }
          }
          if (segmentCacheHitRate !== undefined && segmentTokensPerSec !== undefined) break;
        }
        let blocks = Array.isArray(segmentMetadata?.blocks)
          ? [...segmentMetadata.blocks] as TurnBlock[]
          : canonicalBlocks(segment.messages);
        const hydrated = hydrateSubagentsFromBlocks(blocks, state.subagents[sessionId]);
        blocks = hydrated.blocks;
        newEntries.push({
          id: segmentIndex === 0
            ? `turn-${prompt.id}`
            : `turn-${prompt.id}-${segmentIndex}`,
          type: 'turn',
          promptId: prompt.id,
          turnIndex: prompt.turn_index,
          model: segmentAssistant?.model || prompt.model || undefined,
          blocks,
          subagentIds: hydrated.subagentIds.length > 0 ? hydrated.subagentIds : undefined,
          startTime: segmentMetadata?.startTime ?? promptStartTime,
          endTime: segmentMetadata?.endTime ?? (isCompletedStatus ? promptEndTime : undefined),
          cacheHitRate: segmentCacheHitRate,
          tokensPerSec: segmentTokensPerSec,
          outputTokens: segmentOutputTokens,
          generationMs: segmentGenerationMs,
          turnIds: segmentMetadata?.turnIds,
          interrupted: prompt.status === 'interrupted' || prompt.status === 'cancelled',
        });
      }
      continue;
    }

    // Find user message text from prompt messages
    const userMsgObj = prompt.messages.find((m) => m.role === 'user');
    const restoredSteerText = persistedSteerText(userMsgObj?.content || '');
    const isSteer = restoredSteerText !== null;
    const userMsg = restoredSteerText ?? userMsgObj?.content ?? '';
    const metaImages = userMsgObj?.metadata?._images as
      | { path?: string; mime_type?: string; url?: string; sha256?: string; previewUrl?: string }[]
      | undefined;
    const rawImages = metaImages ?? userMsgObj?.images?.map((img) => ({
      path: img.path,
      mime_type: img.mime_type,
      url: (img as { url?: string }).url,
      sha256: (img as { sha256?: string }).sha256,
      previewUrl: undefined as string | undefined,
    }));
    const images = rawImages?.map((img, i) => ({
      id: `${prompt.id}-img-${i}`,
      previewUrl: img.previewUrl ?? '',
      mimeType: img.mime_type ?? 'image/png',
      path: img.path,
      url: img.url,
      sha256: img.sha256,
    })).filter((img) => img.previewUrl || img.path || img.url);

    // A. Push the user entry
    newEntries.push({
      id: isSteer ? `steer-restored-${prompt.id}` : `user-${prompt.id}`,
      type: 'user',
      promptId: prompt.id,
      text: userMsg,
      model: prompt.model,
      images: images?.length ? images : undefined,
      isSteer: isSteer || undefined,
      steerId: isSteer ? `restored-${prompt.id}` : undefined,
      steerStatus: isSteer ? 'injected' : undefined,
    });

    // B. Reconstruct the turn entry
    const turnIdx = prompt.turn_index;
    let blocks: TurnBlock[] = [];
    let startTime: number | undefined = undefined;
    let endTime: number | undefined = undefined;
    let cacheHitRate: number | undefined = undefined;
    let tokensPerSec: number | undefined = undefined;
    let outputTokens: number | undefined = undefined;
    let generationMs: number | undefined = undefined;
    let turnIds: string[] | undefined = undefined;

    // Find the assistant message in the prompt
    const assistantMsg = prompt.messages.find((m) => m.role === 'assistant');
    if (assistantMsg && assistantMsg.metadata) {
      const meta = assistantMsg.metadata;
      if (Array.isArray(meta.blocks)) {
        blocks = [...meta.blocks];
      }
      startTime = meta.startTime;
      endTime = meta.endTime;
      cacheHitRate = meta.cacheHitRate;
      if (typeof meta.tokensPerSec === 'number' && meta.tokensPerSec > 0) {
        tokensPerSec = meta.tokensPerSec;
      }
      if (typeof meta.outputTokens === 'number') {
        outputTokens = meta.outputTokens;
      }
      if (typeof meta.generationMs === 'number') {
        generationMs = meta.generationMs;
      }
      turnIds = meta.turnIds;
    }
    // Prefer the most recent assistant message's cacheHitRate & tokensPerSec in multi-iteration tool prompts.
    let foundLatestCache = false;
    let foundLatestSpeed = false;
    for (let i = prompt.messages.length - 1; i >= 0; i--) {
      const msg = prompt.messages[i];
      if (msg.role !== 'assistant') continue;
      if (!foundLatestCache && typeof msg.metadata?.cacheHitRate === 'number' && msg.metadata.cacheHitRate >= 0) {
        cacheHitRate = msg.metadata.cacheHitRate;
        foundLatestCache = true;
      }
      if (!foundLatestSpeed && typeof msg.metadata?.tokensPerSec === 'number' && msg.metadata.tokensPerSec > 0) {
        tokensPerSec = msg.metadata.tokensPerSec;
        if (typeof msg.metadata?.outputTokens === 'number') {
          outputTokens = msg.metadata.outputTokens;
        }
        if (typeof msg.metadata?.generationMs === 'number') {
          generationMs = msg.metadata.generationMs;
        }
        foundLatestSpeed = true;
      }
      if (foundLatestCache && foundLatestSpeed) break;
    }

    // Canonical fallback: fold every provider message in order. A prompt may
    // contain several assistant(tool_calls) -> tool -> assistant iterations;
    // restoring only the first assistant silently hid most of the conversation.
    if (blocks.length === 0) {
      blocks = canonicalBlocks(prompt.messages);
    }

    // Fallback timing
    if (!startTime && prompt.started_at) {
      const parsed = new Date(prompt.started_at).getTime();
      if (!isNaN(parsed)) startTime = parsed;
    }
    const isCompletedStatus =
      prompt.status === 'completed' ||
      prompt.status === 'cancelled' ||
      prompt.status === 'failed' ||
      prompt.status === 'interrupted';
    if (isCompletedStatus && !endTime) {
      if (prompt.ended_at) {
        const parsed = new Date(prompt.ended_at).getTime();
        if (!isNaN(parsed)) endTime = parsed;
      }
      if (!endTime && startTime) {
        endTime = startTime + 5000;
      }
      if (!endTime) {
        endTime = Date.now();
      }
    }

    // Resume path: transcript has spawn tool calls but no UI subagent_ref /
    // SubagentEntry projection. Reconstruct both from tool args + results.
    const hydrated = hydrateSubagentsFromBlocks(blocks, state.subagents[sessionId]);
    blocks = hydrated.blocks;
    const subagentIds = hydrated.subagentIds;

    const pStatus = promptStatusByTurn.get(turnIdx);
    newEntries.push({
      id: `turn-${prompt.id}`,
      type: 'turn',
      promptId: prompt.id,
      turnIndex: turnIdx,
      model: assistantMsg?.model || prompt.model || undefined,
      blocks,
      subagentIds: subagentIds.length > 0 ? subagentIds : undefined,
      startTime,
      endTime,
      cacheHitRate,
      tokensPerSec,
      outputTokens,
      generationMs,
      turnIds,
      interrupted: pStatus === 'interrupted' || pStatus === 'cancelled',
    });
  }

  const existingEntries = state.entries[sessionId] ?? [];
  const consumedExistingIndexes = new Set<number>();
  // O(1) lookup by entry id (replaces O(N^2) findIndex inside `.map()`).
  const existingIndexById = new Map<string, number>();
  const existingSteerIndexesByText = new Map<string, number[]>();
  for (let i = 0; i < existingEntries.length; i++) {
    const candidate = existingEntries[i];
    if (!existingIndexById.has(candidate.id)) {
      existingIndexById.set(candidate.id, i);
    }
    if (candidate.type === 'user' && candidate.isSteer && candidate.text) {
      const list = existingSteerIndexesByText.get(candidate.text);
      if (list) list.push(i);
      else existingSteerIndexesByText.set(candidate.text, [i]);
    }
  }
  const mergedEntries = newEntries.map((entry) => {
    let existingIndex = -1;
    const directIdx = existingIndexById.get(entry.id);
    if (directIdx !== undefined && !consumedExistingIndexes.has(directIdx)) {
      existingIndex = directIdx;
    }
    if (existingIndex < 0 && entry.isSteer && entry.text) {
      const steerCandidates = existingSteerIndexesByText.get(entry.text);
      if (steerCandidates) {
        for (const idx of steerCandidates) {
          if (!consumedExistingIndexes.has(idx)) {
            existingIndex = idx;
            break;
          }
        }
      }
    }
    if (existingIndex < 0) return entry;

    consumedExistingIndexes.add(existingIndex);
    const existing = existingEntries[existingIndex];
    if (entry.type === 'turn' && existing.type === 'turn') {
      const existingBlocks = existing.blocks?.length ?? 0;
      const rebuiltBlocks = entry.blocks?.length ?? 0;
      const base = existingBlocks >= rebuiltBlocks ? existing : entry;
      const other = existingBlocks >= rebuiltBlocks ? entry : existing;
      const needsModel = !base.model && Boolean(other.model);
      const needsSpeed = base.tokensPerSec === undefined && other.tokensPerSec !== undefined;
      if (!needsModel && !needsSpeed) return base;
      return {
        ...base,
        model: base.model || other.model,
        tokensPerSec: base.tokensPerSec ?? other.tokensPerSec,
        outputTokens: base.outputTokens ?? other.outputTokens,
        generationMs: base.generationMs ?? other.generationMs,
      };
    }
    if (entry.type === 'user' && existing.type === 'user') {
      if (entry.isSteer) {
        return {
          ...entry,
          id: existing.id,
          steerId: existing.steerId ?? entry.steerId,
          steerStatus: 'injected' as const,
        };
      }
      return existing.text ? existing : entry;
    }
    return entry;
  });

  const rebuiltPromptIds = new Set(visiblePrompts.map((prompt) => prompt.id));
  for (const [index, existing] of existingEntries.entries()) {
    if (consumedExistingIndexes.has(index)) continue;
    // Canonical history is authoritative for prompts in the rebuilt window.
    // Keeping unmatched live segments for those prompts duplicates work and
    // used to push an injected steer card to the end.
    if (existing.promptId && rebuiltPromptIds.has(existing.promptId)) continue;
    if (
      existing.isSteer &&
      mergedEntries.some((entry) => entry.isSteer && entry.text === existing.text)
    ) continue;
    mergedEntries.push(existing);
  }

  state.entries[sessionId] = mergedEntries;
}

// ── Slice ────────────────────────────────────────────────────────────

export const chatSlice = createSlice({
  name: 'chat',
  initialState,
  reducers: {
    loadMorePrompts: (state, action: PayloadAction<{ sessionId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.visiblePromptsCount[sid] += 2;
      rebuildEntries(state, sid);
      bumpStructure(state, sid);
    },
    userMessageSent: (state, action: PayloadAction<{
      text: string;
      model?: string;
      sessionId: string;
      images?: {
        id: string;
        previewUrl: string;
        mimeType: string;
        path?: string;
        url?: string;
        sha256?: string;
      }[];
    }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);

      state.entries[sid].push({
        id: `user-${crypto.randomUUID()}`,
        type: 'user',
        promptId: Date.now().toString(),
        text: action.payload.text,
        model: action.payload.model,
        images: action.payload.images,
        createdAt: Date.now(),
      });
      const newPrompt: FrontendPrompt = {
        id: `user-prompt-${Date.now()}-${Math.random()}`,
        session_id: sid,
        turn_index: state.allPrompts[sid].length,
        model: action.payload.model ?? '',
        status: 'running',
        token_usage: {},
        started_at: new Date().toISOString(),
        ended_at: null,
        created_at: new Date().toISOString(),
        messages: [{
          role: 'user',
          content: action.payload.text,
          model: action.payload.model,
          metadata: action.payload.images?.length
            ? {
                _images: action.payload.images.map((img) => ({
                  path: img.path ?? '',
                  mime_type: img.mimeType,
                  url: img.url,
                  sha256: img.sha256,
                  previewUrl: img.previewUrl,
                })),
              }
            : undefined,
        }],
      };
      state.allPrompts[sid].push(newPrompt);
      const nextTurnIdx =
        (state.promptHeaders?.[sid]?.length ?? 0) > 0
          ? (state.promptHeaders![sid][state.promptHeaders![sid].length - 1].turn_index + 1)
          : newPrompt.turn_index;
      (state.promptHeaders ??= {})[sid] ??= [];
      state.promptHeaders[sid].push({
        id: newPrompt.id,
        session_id: sid,
        turn_index: nextTurnIdx,
        model: newPrompt.model,
        status: 'running',
        started_at: newPrompt.started_at,
        ended_at: null,
        created_at: newPrompt.created_at,
        user_preview: action.payload.text.replace(/\s+/g, ' ').trim().slice(0, 120),
      });
      // Materialize only the newly appended prompt. Raising this to the full
      // prompt count would claim that older, hidden prompts exist in `entries`
      // and the next full save would silently omit them.
      state.visiblePromptsCount[sid] = Math.min(
        state.allPrompts[sid].length,
        state.visiblePromptsCount[sid] + 1,
      );

      state.processing[sid] = true;
      state._resumedFromBackend[sid] = false;
      touchSessionLru(state, sid);
      bumpStructure(state, sid);
      // Keep durable plans across sends — do not wipe todo/parked on user message.

      state.entries[sid].push({
        id: `turn-pending-${Date.now()}`,
        type: 'turn',
        promptId: newPrompt.id,
        turnIndex: state.allPrompts[sid].length - 1,
        model: action.payload.model,
        blocks: [],
        startTime: Date.now(),
      });
    },
    runIdSet: (state, action: PayloadAction<{
      runId: string;
      sessionId: string;
      promptId?: string;
      images?: {
        id?: string;
        previewUrl?: string;
        mimeType: string;
        path: string;
        url?: string;
        sha256?: string;
      }[];
    }>) => {
      const { runId, sessionId: sid, promptId, images } = action.payload;
      ensureSession(state, sid);

      state.runId[sid] = runId;
      state.lastRunId[sid] = runId;
      state.runIdToSessionId[runId] = sid;
      state.runState[sid] = 'running';

      // Patch the latest optimistic user entry with persisted attachment refs
      // so retry / resume within-session can reuse content-hash paths.
      if (images && images.length > 0) {
        for (let i = state.entries[sid].length - 1; i >= 0; i--) {
          const entry = state.entries[sid][i];
          if (entry.type !== 'user') continue;
          entry.images = images.map((img, idx) => ({
            id: img.id ?? entry.images?.[idx]?.id ?? `img-${idx}`,
            previewUrl: img.previewUrl ?? entry.images?.[idx]?.previewUrl ?? '',
            mimeType: img.mimeType,
            path: img.path,
            url: img.url,
            sha256: img.sha256,
          }));
          break;
        }
      }

      // Bind entry/prompt identity ONLY from the backend prompts-table id.
      // Never use runId as promptId — they are different UUIDs.
      if (!promptId) return;

      const entries = state.entries[sid];
      let lastUserIndex = -1;
      for (let i = entries.length - 1; i >= 0; i--) {
        if (entries[i].type === 'user') {
          lastUserIndex = i;
          break;
        }
      }
      if (lastUserIndex !== -1) {
        entries[lastUserIndex].id = `user-${promptId}`;
        entries[lastUserIndex].promptId = promptId;
      }

      let lastTurnIndex = -1;
      for (let i = entries.length - 1; i >= 0; i--) {
        if (entries[i].type === 'turn') {
          lastTurnIndex = i;
          break;
        }
      }
      if (lastTurnIndex !== -1 && lastTurnIndex > lastUserIndex) {
        entries[lastTurnIndex].id = `turn-${promptId}`;
        entries[lastTurnIndex].promptId = promptId;
      }

      const prompts = state.allPrompts[sid];
      if (prompts.length > 0) {
        const lastPrompt = prompts[prompts.length - 1];
        if (lastPrompt.status === 'running' || lastPrompt.id.startsWith('user-prompt-') || lastPrompt.id.startsWith('retry-prompt-')) {
          const oldId = lastPrompt.id;
          lastPrompt.id = promptId;
          const headers = state.promptHeaders?.[sid];
          if (headers && headers.length > 0) {
            const lastHeader = headers[headers.length - 1];
            if (lastHeader.id === oldId || lastHeader.status === 'running') {
              lastHeader.id = promptId;
            }
          }
        }
      }
    },
    agentEventsBatch: (state, action: PayloadAction<Array<string | Record<string, unknown>>>) => {
      for (const payload of action.payload) {
        processSingleEvent(state, payload);
      }
    },
    toolApprovalResponded: (state, action: PayloadAction<{ sessionId: string; promptId: string; approved: boolean }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);

      bumpStructure(state, sid);
      for (const entry of state.entries[sid]) {
        if (entry.type !== 'turn' || !entry.blocks) continue;
        const block = entry.blocks.find((b) => b.type === 'approval' && b.prompt_id === action.payload.promptId);
        if (block && block.type === 'approval') {
          block.status = action.payload.approved ? 'approved' : 'denied';
          return;
        }
      }
      for (const sa of Object.values(state.subagents[sid])) {
        if (!sa.blocks) continue;
        const saBlock = sa.blocks.find((b) => b.type === 'approval' && b.prompt_id === action.payload.promptId);
        if (saBlock && saBlock.type === 'approval') {
          saBlock.status = action.payload.approved ? 'approved' : 'denied';
          return;
        }
      }
    },
    clarificationAnswered: (state, action: PayloadAction<{
      sessionId: string;
      promptId: string;
      answers: Record<string, string[]>;
    }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      bumpStructure(state, sid);
      for (const entry of state.entries[sid]) {
        if (entry.type !== 'turn' || !entry.blocks) continue;
        const block = entry.blocks.find(
          (b) => b.type === 'clarification' && b.prompt_id === action.payload.promptId
        );
        if (block && block.type === 'clarification') {
          block.status = 'answered';
          block.answers = action.payload.answers;
          return;
        }
      }
    },
    goalCleared: (state, action: PayloadAction<{ sessionId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.goal[sid] = null;
      state.goalCompleted[sid] = false;
      state.todo[sid] = [];
      state.parkedPlans[sid] = [];
      state.plans[sid] = [];
      state.activePlanId[sid] = null;
      state.activePlanTitle[sid] = null;
    },
    plansHydrated: (
      state,
      action: PayloadAction<{
        sessionId: string;
        items: TodoItem[];
        parked: ParkedPlan[];
        plans?: PlanDetail[];
        activePlanId?: string | null;
        activePlanTitle?: string | null;
      }>,
    ) => {
      const { sessionId: sid, items, parked, plans, activePlanId, activePlanTitle } = action.payload;
      ensureSession(state, sid);
      state.todo[sid] = items ?? [];
      state.parkedPlans[sid] = parked ?? [];
      state.plans[sid] = plans ?? [];
      state.activePlanId[sid] = activePlanId ?? null;
      state.activePlanTitle[sid] = activePlanTitle ?? null;
    },
    sessionCompacted: (
      state,
      action: PayloadAction<{
        sessionId: string;
        strategy: string;
        tokensBefore: number;
        tokensAfter: number;
        summary?: string;
        code?: string;
        severity?: string;
      }>,
    ) => {
      const {
        sessionId: sid,
        strategy,
        tokensBefore,
        tokensAfter,
        summary,
        code = 'context_compacted',
        severity = 'info',
      } = action.payload;
      ensureSession(state, sid);
      state.contextUsageRevision[sid] += 1;
      bumpStructure(state, sid);

      const entries = state.entries[sid];
      let targetTurn = null;
      for (let i = entries.length - 1; i >= 0; i--) {
        if (entries[i].type === 'turn') {
          targetTurn = entries[i];
          break;
        }
      }
      const noticeBlock: TurnBlock = {
        type: 'notice',
        text: summary ?? `${strategy}: ${tokensBefore} → ${tokensAfter} tokens`,
        code,
        severity,
        recoverable: false,
        strategy,
        tokens_before: tokensBefore,
        tokens_after: tokensAfter,
      };
      if (targetTurn && targetTurn.type === 'turn') {
        targetTurn.blocks ??= [];
        const existingIdx = targetTurn.blocks.findIndex(
          (b) => b.type === 'notice' && b.code === code,
        );
        if (existingIdx >= 0) {
          targetTurn.blocks[existingIdx] = noticeBlock;
        } else {
          targetTurn.blocks.push(noticeBlock);
        }
      } else {
        entries.push({
          id: `compact-${Date.now()}`,
          type: 'turn',
          blocks: [noticeBlock],
          startTime: Date.now(),
          endTime: Date.now(),
        });
      }
    },
    agentAborted: (state, action: PayloadAction<{ sessionId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);

      state.processing[sid] = false;
      bumpStructure(state, sid);
      const entries = state.entries[sid];
      const last = entries[entries.length - 1];
      if (last && last.type === 'turn' && !last.endTime) {
        last.endTime = Date.now();
        stopDanglingSubagents(state.subagents[sid] ?? {}, last);
        if (last.blocks) {
          clearRecoverableNotices(last.blocks);
          last.blocks.push({ type: 'error', text: '— Interrupted —' });
        }
      }
    },
    sendFailed: (state, action: PayloadAction<{ sessionId: string; error: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.processing[sid] = false;
      state.runState[sid] = 'failed';
      bumpStructure(state, sid);
      const entries = state.entries[sid];
      const lastEntry = entries[entries.length - 1];
      if (lastEntry && lastEntry.type === 'turn' && !lastEntry.endTime) {
        lastEntry.endTime = Date.now();
        lastEntry.blocks = [{ type: 'error', text: action.payload.error }];
      } else {
        entries.push({
          id: `error-${Date.now()}`,
          type: 'turn',
          blocks: [{ type: 'error', text: action.payload.error }],
          startTime: Date.now(),
          endTime: Date.now(),
        });
      }
    },
    viewSubagent: (state, action: PayloadAction<{ sessionId: string; id: string; name: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      // Replace path with a single segment so sibling subagents (Overview / chat cards)
      // switch views instead of stacking into a fake nested breadcrumb.
      state.viewingSubagentPath[sid] = [{ id: action.payload.id, name: action.payload.name }];
    },
    popSubagentView: (state, action: PayloadAction<{ sessionId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.viewingSubagentPath[sid].pop();
    },
    clearSubagentView: (state, action: PayloadAction<{ sessionId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.viewingSubagentPath[sid] = [];
    },
    setResyncing: (state, action: PayloadAction<{ runId: string; value: boolean }>) => {
      state.resyncingByRun[action.payload.runId] = action.payload.value;
    },
    clearPendingGap: (state, action: PayloadAction<string>) => {
      delete state.pendingGapByRun[action.payload];
    },
    cacheSkills: (state, action: PayloadAction<{
      skills: import('./types').SkillManifest[];
      scopeKey: string;
    }>) => {
      state.skillsCache = {
        skills: action.payload.skills,
        loadedAt: Date.now(),
        scopeKey: action.payload.scopeKey,
      };
    },
    steerMessageQueued: (state, action: PayloadAction<{ sessionId: string; steerId: string; text: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);

      const { steerId, text } = action.payload;
      state.steerQueue[sid].push({
        steerId,
        text,
        status: 'pending',
        timestamp: Date.now(),
      });
      state.entries[sid].push({
        id: `steer-${steerId}`,
        type: 'user',
        text,
        isSteer: true,
        steerId,
        steerStatus: 'pending',
        createdAt: Date.now(),
      });
    },
    steerMessageCancelled: (state, action: PayloadAction<{ sessionId: string; steerId: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);

      const { steerId } = action.payload;
      state.steerQueue[sid] = state.steerQueue[sid].filter((s) => s.steerId !== steerId);
      state.entries[sid] = state.entries[sid].filter(
        (e) => !(e.type === 'user' && e.isSteer && e.steerId === steerId)
      );
    },
    // ── Follow-up message queue (default while agent is processing) ──
    messageQueued: (
      state,
      action: PayloadAction<{
        sessionId: string;
        id?: string;
        text: string;
        images?: PendingImage[];
        agentMentions?: AgentMentionPayload[];
        workflowMentions?: WorkflowMentionPayload[];
        createdAt?: number;
      }>,
    ) => {
      const { sessionId: sid, text, images, agentMentions, workflowMentions } = action.payload;
      if (!text.trim() && !(images && images.length > 0)) return;
      ensureSession(state, sid);
      state.queuedMessages[sid].push({
        id: action.payload.id ?? crypto.randomUUID(),
        text,
        images: images?.length ? images : undefined,
        agentMentions: agentMentions?.length ? agentMentions : undefined,
        workflowMentions: workflowMentions?.length ? workflowMentions : undefined,
        createdAt: action.payload.createdAt ?? Date.now(),
      });
    },
    queuedMessagePrepended: (
      state,
      action: PayloadAction<{
        sessionId: string;
        item: QueuedMessage;
      }>,
    ) => {
      const { sessionId: sid, item } = action.payload;
      ensureSession(state, sid);
      if (!state.queuedMessages[sid].some((m) => m.id === item.id)) {
        state.queuedMessages[sid].unshift(item);
      }
    },
    queuedMessageUpdated: (
      state,
      action: PayloadAction<{
        sessionId: string;
        id: string;
        text: string;
        agentMentions?: AgentMentionPayload[];
        workflowMentions?: WorkflowMentionPayload[];
      }>,
    ) => {
      const { sessionId: sid, id, text, agentMentions, workflowMentions } = action.payload;
      ensureSession(state, sid);
      const target = state.queuedMessages[sid].find((m) => m.id === id);
      if (!target) return;
      const trimmed = text.trim();
      if (!trimmed && !(target.images && target.images.length > 0)) return;
      target.text = trimmed;
      if (agentMentions !== undefined) {
        target.agentMentions = agentMentions.length ? agentMentions : undefined;
      }
      if (workflowMentions !== undefined) {
        target.workflowMentions = workflowMentions.length ? workflowMentions : undefined;
      }
      if (state.editingQueuedMessageId?.[sid] === id) {
        state.editingQueuedMessageId[sid] = null;
      }
    },
    queuedMessageRemoved: (
      state,
      action: PayloadAction<{
        sessionId: string;
        id: string;
        keepBlobUrls?: boolean;
      }>,
    ) => {
      const { sessionId: sid, id, keepBlobUrls } = action.payload;
      ensureSession(state, sid);
      const list = state.queuedMessages[sid];
      const idx = list.findIndex((m) => m.id === id);
      if (idx === -1) return;
      const [removed] = list.splice(idx, 1);
      if (!keepBlobUrls && removed.images?.length) {
        revokeBlobUrlsInPendingImages(removed.images);
      }
      if (state.editingQueuedMessageId?.[sid] === id) {
        state.editingQueuedMessageId[sid] = null;
      }
    },
    queuedMessageEditingSet: (
      state,
      action: PayloadAction<{
        sessionId: string;
        id: string | null;
      }>,
    ) => {
      const { sessionId: sid, id } = action.payload;
      ensureSession(state, sid);
      (state.editingQueuedMessageId ??= {})[sid] = id;
    },
    // ── /btw side-channel ──────────────────────────────────────────
    btwAsked: (state, action: PayloadAction<{ sessionId: string; id: string; question: string }>) => {
      const sid = action.payload.sessionId;
      ensureSession(state, sid);
      state.btwEntries[sid].push({
        id: action.payload.id,
        question: action.payload.question,
        answer: '',
        isStreaming: true,
        startTime: Date.now(),
      });
    },
    btwDelta: (state, action: PayloadAction<{ sessionId: string; id: string; text: string }>) => {
      const list = state.btwEntries[action.payload.sessionId];
      if (!list) return;
      const e = list.find((x) => x.id === action.payload.id);
      if (e) e.answer += action.payload.text;
    },
    btwDone: (state, action: PayloadAction<{ sessionId: string; id: string }>) => {
      const list = state.btwEntries[action.payload.sessionId];
      if (!list) return;
      const e = list.find((x) => x.id === action.payload.id);
      if (e) { e.isStreaming = false; e.endTime = Date.now(); }
    },
    btwError: (state, action: PayloadAction<{ sessionId: string; id: string; text: string }>) => {
      const list = state.btwEntries[action.payload.sessionId];
      if (!list) return;
      const e = list.find((x) => x.id === action.payload.id);
      if (e) { e.isStreaming = false; if (!e.answer) e.answer = `⚠ ${action.payload.text}`; e.endTime = Date.now(); }
    },

  },
  extraReducers: (builder) => {
    builder.addCase(invalidateSkillsCache.fulfilled, (state) => {
      state.skillsCache = null;
    });
    builder.addCase(resumeSession.pending, (state, action) => {
      const arg = action.meta.arg;
      const sessionId = typeof arg === 'string' ? arg : arg.sessionId;
      state.isResuming[sessionId] = true;
    });
    builder.addCase(resumeSession.rejected, (state, action) => {
      const arg = action.meta.arg;
      const sessionId = typeof arg === 'string' ? arg : arg.sessionId;
      state.isResuming[sessionId] = false;
    });
    builder.addCase(resumeSession.fulfilled, (state, action) => {
      const arg = action.meta.arg;
      const argSessionId = typeof arg === 'string' ? arg : arg.sessionId;
      const forceRefresh = typeof arg === 'object' && arg !== null && arg.force === true;
      const sessionId = action.payload.meta.id;
      state.isResuming[argSessionId] = false;
      state.isResuming[sessionId] = false;
      const meta = action.payload.meta as {
        pinned_goal?: string | null;
        goal_completed?: boolean;
      };
      // Always hydrate session-level goal (even if entries already cached).
      ensureSession(state, sessionId);
      touchSessionLru(state, sessionId);
      state.goal[sessionId] = meta.pinned_goal?.trim() ? meta.pinned_goal : null;
      state.goalCompleted[sessionId] = !!meta.goal_completed;
      if (!forceRefresh && state.entries[sessionId]?.length > 0) return;
      const { prompts, has_more, oldest_turn_index, prompt_headers } = action.payload;
      state.entries[sessionId] = [];
      state.subagents[sessionId] = {};
      state.allPrompts[sessionId] = prompts ?? [];
      state.promptHeaders![sessionId] = prompt_headers ?? [];
      state.hasMorePrompts![sessionId] = Boolean(has_more);
      state.oldestTurnIndex![sessionId] =
        oldest_turn_index !== undefined
          ? oldest_turn_index
          : (state.allPrompts[sessionId][0]?.turn_index ?? null);
      state.loadingOlderPrompts![sessionId] = false;
      state.processing[sessionId] = state.allPrompts[sessionId].some(p => p.status === 'running');
      // Initially render only the last 2 prompts (or 1 if only 1 exists)
      state.visiblePromptsCount[sessionId] = Math.min(2, state.allPrompts[sessionId].length);
      rebuildEntries(state, sessionId);
      state._resumedFromBackend[sessionId] = true;
      bumpStructure(state, sessionId);
    });
    builder.addCase(fetchOlderPrompts.pending, (state, action) => {
      const sid = action.meta.arg.sessionId;
      ensureSession(state, sid);
      state.loadingOlderPrompts![sid] = true;
    });
    builder.addCase(fetchOlderPrompts.rejected, (state, action) => {
      const sid = action.meta.arg.sessionId;
      ensureSession(state, sid);
      state.loadingOlderPrompts![sid] = false;
    });
    builder.addCase(fetchOlderPrompts.fulfilled, (state, action) => {
      const sid = action.payload.meta.id;
      ensureSession(state, sid);
      state.loadingOlderPrompts![sid] = false;
      const incoming = action.payload.prompts ?? [];
      const existing = state.allPrompts[sid];
      const existingIds = new Set(existing.map((p) => p.id));
      const olderUnique = incoming.filter((p) => !existingIds.has(p.id));
      if (olderUnique.length > 0) {
        state.allPrompts[sid] = [...olderUnique, ...existing];
        state.visiblePromptsCount[sid] = Math.min(
          state.allPrompts[sid].length,
          state.visiblePromptsCount[sid] + olderUnique.length,
        );
      }
      state.hasMorePrompts![sid] = Boolean(action.payload.has_more);
      if (action.payload.oldest_turn_index !== undefined && action.payload.oldest_turn_index !== null) {
        state.oldestTurnIndex![sid] = action.payload.oldest_turn_index;
      } else if (state.allPrompts[sid].length > 0) {
        state.oldestTurnIndex![sid] = state.allPrompts[sid][0].turn_index;
      }
      if (olderUnique.length > 0) {
        rebuildEntries(state, sid);
        bumpStructure(state, sid);
      }
    });
    builder.addCase(setActiveSession, (state, action) => {
      const sessionId = action.payload;
      if (sessionId && state.entries[sessionId]) {
        touchSessionLru(state, sessionId);
      }
    });
    builder.addCase(deleteSession.fulfilled, (state, action) => {
      const { sessionId } = action.payload;
      purgeSessionData(state, sessionId, true);
      clearSessionDraft(sessionId);
    });
  },
});

// ── Exports ──────────────────────────────────────────────────────────

export const {
  userMessageSent,
  agentEventsBatch,
  toolApprovalResponded,
  clarificationAnswered,
  goalCleared,
  plansHydrated,
  sessionCompacted,
  agentAborted,
  loadMorePrompts,
  sendFailed,
  runIdSet,
  viewSubagent,
  popSubagentView,
  clearSubagentView,
  setResyncing,
  clearPendingGap,
  cacheSkills,
  steerMessageQueued,
  steerMessageCancelled,
  messageQueued,
  queuedMessagePrepended,
  queuedMessageUpdated,
  queuedMessageRemoved,
  queuedMessageEditingSet,
  btwAsked,
  btwDelta,
  btwDone,
  btwError,
} = chatSlice.actions;
export default chatSlice.reducer;
