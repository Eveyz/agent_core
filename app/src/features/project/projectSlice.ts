import { createSlice, createAsyncThunk, PayloadAction } from '@reduxjs/toolkit';
import { invoke } from '@tauri-apps/api/core';

export interface Project {
  id: string;
  name: string;
  path: string;
  pinned?: boolean;
  pinned_at?: string;
  created_at: string;
  updated_at: string;
}

export type SessionWorkspaceMode = 'direct' | 'isolated';
export type SessionIsolationKind = 'none' | 'git_worktree' | 'cow_clone';

export interface SessionMeta {
  id: string;
  title: string;
  summary: string;
  start_time: string;
  end_time: string | null;
  message_count: number;
  cwd: string;
  model_used: string;
  tags: string[];
  archived: boolean;
  parent_session_id: string | null;
  session_type: string;
  process_time_ms: number;
  thought_time_ms: number;
  pinned_goal?: string | null;
  goal_completed?: boolean;
  pinned?: boolean;
  pinned_at?: string;
  workspace_mode?: SessionWorkspaceMode | string;
  isolation_kind?: SessionIsolationKind | string;
  worktree_branch?: string;
  base_commit?: string;
  source_project_path?: string;
  created_at: string;
  updated_at: string;
}

export interface SessionArtifact {
  id: string;
  session_id: string;
  prompt_id: string;
  kind: 'plan' | 'walkthrough' | 'task' | 'media' | 'document' | 'file' | string;
  name: string;
  path: string;
  relative_path: string;
  source_tool: string;
  size_bytes: number;
  created_at: string;
  updated_at: string;
}

export interface WorkspaceDiffEntry {
  relative_path: string;
  status: 'added' | 'modified' | 'deleted';
  size_bytes: number;
}

export interface ApplyBackReport {
  applied_count: number;
  upserted_paths: string[];
  deleted_paths: string[];
  summary: string;
}

export interface FrontendMessage {
  role: string;
  content: string;
  /** Model that ran this prompt; persisted per-message so each restored
   * message shows its own model instead of the global current one. */
  model?: string;
  tool_calls?: any[];
  tool_call_id?: string;
  name?: string;
  /** Prompt this message belongs to (from backend prompts table). */
  prompt_id?: string;
  metadata?: Record<string, any>;
  images?: { path: string; mime_type: string; url?: string; sha256?: string }[];
}

export interface FrontendPrompt {
  id: string;
  session_id: string;
  turn_index: number;
  model: string;
  status: string;
  token_usage: Record<string, unknown>;
  started_at: string | null;
  ended_at: string | null;
  created_at: string;
  messages: FrontendMessage[];
}

export interface PromptHeader {
  id: string;
  session_id: string;
  turn_index: number;
  model: string;
  status: string;
  started_at: string | null;
  ended_at: string | null;
  created_at: string;
  user_preview: string;
}

export interface ResumeSessionResult {
  meta: SessionMeta;
  /** Optional/omitted in paginated responses (kept optional for backward compatibility with tests). */
  messages?: FrontendMessage[];
  prompts: FrontendPrompt[];
  /** Total persisted prompts in this session. */
  total_prompts?: number;
  /** True when older prompts exist in SQLite before `oldest_turn_index`. */
  has_more?: boolean;
  /** Lowest `turn_index` in `prompts` (keyset cursor for loading older pages). */
  oldest_turn_index?: number | null;
  /** Lightweight headers for all prompts (sent on initial tail load). */
  prompt_headers?: PromptHeader[];
}

interface ProjectState {
  projects: Project[];
  sessions: Record<string, SessionMeta[]>; // project_id -> sessions
  activeProjectId: string | null;
  activeSessionId: string | null;
  loading: boolean;
  error: string | null;
}

const STORAGE_KEY = 'agent_core_active_project';
const SESSION_KEY = 'agent_core_active_session';

const savedActiveId = localStorage.getItem(STORAGE_KEY);
const savedActiveSessionId = localStorage.getItem(SESSION_KEY);

/** Sort sessions by last activity (newest first), stable tie-breaker on id. */
export function sortSessionsByActivity(sessions: SessionMeta[]): SessionMeta[] {
  const len = sessions.length;
  if (len <= 1) return sessions.slice();

  // Fast O(N) check: SQLite already returns `ORDER BY updated_at DESC`, so avoid
  // O(N log N) sorting and temporary `Date` allocations when already ordered.
  const timestamps = new Array<number>(len);
  let alreadySorted = true;
  for (let i = 0; i < len; i++) {
    const ts = Date.parse(sessions[i].updated_at);
    timestamps[i] = Number.isFinite(ts) ? ts : 0;
    if (i > 0) {
      const prev = timestamps[i - 1];
      if (prev < timestamps[i] || (prev === timestamps[i] && sessions[i - 1].id.localeCompare(sessions[i].id) < 0)) {
        alreadySorted = false;
      }
    }
  }
  if (alreadySorted) return sessions.slice();

  const indexed = sessions.map((session, i) => ({ session, ts: timestamps[i] }));
  indexed.sort((a, b) => {
    const diff = b.ts - a.ts;
    if (diff !== 0) return diff;
    return b.session.id.localeCompare(a.session.id);
  });
  return indexed.map((item) => item.session);
}

/** Find which project owns a session in the loaded sidebar cache. */
export function findProjectIdForSession(
  sessions: Record<string, SessionMeta[]>,
  sessionId: string,
): string | null {
  for (const [projectId, list] of Object.entries(sessions)) {
    if (list.some((s) => s.id === sessionId)) return projectId;
  }
  return null;
}

function patchSessionActivity(
  state: ProjectState,
  sessionId: string,
  updatedAt: string,
  messageCount?: number,
): void {
  for (const [projectId, list] of Object.entries(state.sessions)) {
    const session = list.find((s) => s.id === sessionId);
    if (!session) continue;
    const incoming = Date.parse(updatedAt);
    const current = Date.parse(session.updated_at);
    if (!Number.isFinite(current) || incoming >= current) {
      session.updated_at = updatedAt;
    }
    if (messageCount !== undefined) {
      session.message_count = messageCount;
    }
    state.sessions[projectId] = sortSessionsByActivity(list);
    return;
  }
}

const initialState: ProjectState = {
  projects: [],
  sessions: {},
  activeProjectId: savedActiveId,
  activeSessionId: savedActiveSessionId,
  loading: false,
  error: null,
};

// ── Project thunks ───────────────────────────────────────────────────

export const fetchProjects = createAsyncThunk('project/fetchProjects', async (_, { rejectWithValue }) => {
  try {
    const raw = await invoke<Record<string, unknown>[]>('list_projects');
    return raw.map(normalizeProject);
  } catch (e) {
    return rejectWithValue(String(e));
  }
});

export const createProject = createAsyncThunk('project/createProject', async (path: string, { rejectWithValue }) => {
  try {
    const raw = await invoke<Record<string, unknown>>('create_project', { path });
    return normalizeProject(raw);
  } catch (e) {
    return rejectWithValue(String(e));
  }
});

export const createNewProject = createAsyncThunk(
  'project/createNewProject',
  async ({ name, path }: { name: string; path: string }, { rejectWithValue }) => {
    try {
      const raw = await invoke<Record<string, unknown>>('create_new_project', { name, path });
      return normalizeProject(raw);
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const setProjectPinned = createAsyncThunk(
  'project/setProjectPinned',
  async ({ projectId, pinned }: { projectId: string; pinned: boolean }, { rejectWithValue }) => {
    try {
      await invoke('set_project_pinned', { projectId, pinned });
      return { projectId, pinned, pinnedAt: pinned ? new Date().toISOString() : '' };
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const setSessionPinned = createAsyncThunk(
  'project/setSessionPinned',
  async (
    { sessionId, projectId, pinned }: { sessionId: string; projectId: string; pinned: boolean },
    { rejectWithValue }
  ) => {
    try {
      await invoke('set_session_pinned', { sessionId, pinned });
      return { sessionId, projectId, pinned, pinnedAt: pinned ? new Date().toISOString() : '' };
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const deleteProject = createAsyncThunk('project/deleteProject', async (projectId: string, { rejectWithValue }) => {
  try {
    await invoke('delete_project', { projectId });
    return projectId;
  } catch (e) {
    return rejectWithValue(String(e));
  }
});

export const renameProject = createAsyncThunk(
  'project/renameProject',
  async ({ projectId, newName }: { projectId: string; newName: string }, { rejectWithValue }) => {
    try {
      await invoke('rename_project', { projectId, newName });
      return { projectId, newName };
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export type FetchProjectSessionsArg =
  | string
  | { projectId: string; force?: boolean };

const PROJECT_SESSIONS_TTL_MS = 15_000;
const projectSessionsFetchedAt = new Map<string, number>();
const projectSessionsInFlight = new Set<string>();

export const fetchProjectSessions = createAsyncThunk(
  'project/fetchProjectSessions',
  async (arg: FetchProjectSessionsArg, { rejectWithValue }) => {
    const projectId = typeof arg === 'string' ? arg : arg.projectId;
    projectSessionsInFlight.add(projectId);
    try {
      const raw = await invoke<Record<string, unknown>[]>('get_project_sessions', { projectId });
      projectSessionsFetchedAt.set(projectId, Date.now());
      return { projectId, sessions: raw.map(normalizeSession) };
    } catch (e) {
      return rejectWithValue(String(e));
    } finally {
      projectSessionsInFlight.delete(projectId);
    }
  },
  {
    condition: (arg, { getState }) => {
      const projectId = typeof arg === 'string' ? arg : arg.projectId;
      const force = typeof arg === 'object' && arg !== null && arg.force === true;
      if (force) return true;
      if (projectSessionsInFlight.has(projectId)) return false;
      const lastFetched = projectSessionsFetchedAt.get(projectId);
      const state = getState() as { project?: ProjectState } | undefined;
      const hasCached = state?.project?.sessions?.[projectId] !== undefined;
      if (hasCached && lastFetched !== undefined && Date.now() - lastFetched < PROJECT_SESSIONS_TTL_MS) {
        return false;
      }
      return true;
    },
  },
);

// ── Session thunks ───────────────────────────────────────────────────

export type CreateSessionArg =
  | string
  | { projectId: string; workspaceMode?: SessionWorkspaceMode };

export const createSession = createAsyncThunk(
  'project/createSession',
  async (arg: CreateSessionArg, { rejectWithValue }) => {
    const projectId = typeof arg === 'string' ? arg : arg.projectId;
    const workspaceMode = typeof arg === 'string' ? undefined : arg.workspaceMode;
    try {
      const payload: Record<string, unknown> = { projectId };
      if (workspaceMode) {
        payload.workspaceMode = workspaceMode;
      }
      const raw = await invoke<Record<string, unknown>>('create_session', payload);
      return { projectId, session: normalizeSession(raw) };
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const deleteSession = createAsyncThunk(
  'project/deleteSession',
  async ({ sessionId, projectId }: { sessionId: string; projectId: string }, { rejectWithValue }) => {
    try {
      await invoke('delete_session', { sessionId });
      return { sessionId, projectId };
    } catch (e) {
      console.error('delete_session failed:', e);
      return rejectWithValue(String(e));
    }
  }
);

export const renameSession = createAsyncThunk(
  'project/renameSession',
  async ({ sessionId, projectId, newTitle }: { sessionId: string; projectId: string; newTitle: string }, { rejectWithValue }) => {
    try {
      await invoke('rename_session', { sessionId, newTitle });
      return { sessionId, projectId, newTitle };
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export type ResumeSessionArg =
  | string
  | { sessionId: string; force?: boolean; limit?: number };

export const INITIAL_RESUME_PROMPT_LIMIT = 4;
export const OLDER_PROMPTS_PAGE_LIMIT = 4;

export const resumeSession = createAsyncThunk(
  'project/resumeSession',
  async (arg: ResumeSessionArg, { rejectWithValue }) => {
    const sessionId = typeof arg === 'string' ? arg : arg.sessionId;
    const limit = typeof arg === 'string' ? INITIAL_RESUME_PROMPT_LIMIT : (arg.limit ?? INITIAL_RESUME_PROMPT_LIMIT);
    try {
      const result = await invoke<ResumeSessionResult>('resume_session', {
        sessionId,
        limit,
      });
      return result;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

export const fetchOlderPrompts = createAsyncThunk(
  'project/fetchOlderPrompts',
  async (
    { sessionId, beforeTurnIndex, limit = OLDER_PROMPTS_PAGE_LIMIT }: {
      sessionId: string;
      beforeTurnIndex: number;
      limit?: number;
    },
    { rejectWithValue }
  ) => {
    try {
      const result = await invoke<ResumeSessionResult>('resume_session', {
        sessionId,
        limit,
        beforeTurnIndex,
      });
      return result;
    } catch (e) {
      return rejectWithValue(String(e));
    }
  }
);

// ── Normalizers ──────────────────────────────────────────────────────

function normalizeProject(raw: Record<string, unknown>): Project {
  return {
    id: (raw.id as string) ?? '',
    name: (raw.name as string) ?? '',
    path: (raw.path as string) ?? '',
    pinned: Boolean(raw.pinned),
    pinned_at: (raw.pinned_at as string) ?? '',
    created_at: (raw.created_at as string) ?? '',
    updated_at: (raw.updated_at as string) ?? '',
  };
}

function normalizeSession(raw: Record<string, unknown>): SessionMeta {
  return {
    id: (raw.id as string) ?? '',
    title: (raw.title as string) ?? '',
    summary: (raw.summary as string) ?? '',
    start_time: (raw.start_time as string) ?? '',
    end_time: (raw.end_time as string) ?? null,
    message_count: (raw.message_count as number) ?? 0,
    cwd: (raw.cwd as string) ?? '',
    model_used: (raw.model_used as string) ?? '',
    tags: (raw.tags as string[]) ?? [],
    archived: (raw.archived as boolean) ?? false,
    parent_session_id: (raw.parent_session_id as string) ?? null,
    session_type: (raw.session_type as string) ?? 'main',
    process_time_ms: (raw.process_time_ms as number) ?? 0,
    thought_time_ms: (raw.thought_time_ms as number) ?? 0,
    pinned_goal: (raw.pinned_goal as string | null | undefined) ?? null,
    goal_completed: Boolean(raw.goal_completed),
    pinned: Boolean(raw.pinned),
    pinned_at: (raw.pinned_at as string) ?? '',
    workspace_mode: ((raw.workspace_mode as string) || 'direct') as SessionWorkspaceMode,
    isolation_kind: ((raw.isolation_kind as string) || 'none') as SessionIsolationKind,
    worktree_branch: (raw.worktree_branch as string) ?? '',
    base_commit: (raw.base_commit as string) ?? '',
    source_project_path: (raw.source_project_path as string) ?? '',
    created_at: (raw.created_at as string) ?? '',
    updated_at: (raw.updated_at as string) ?? '',
  };
}

/** Look up the currently active session's metadata from the loaded sidebar cache. */
export function selectActiveSessionMeta(state: {
  project: ProjectState;
}): SessionMeta | undefined {
  const { activeSessionId, activeProjectId, sessions } = state.project;
  if (!activeSessionId) return undefined;
  if (activeProjectId) {
    const activeList = sessions[activeProjectId];
    if (activeList) {
      const found = activeList.find((s) => s.id === activeSessionId);
      if (found) return found;
    }
  }
  for (const key in sessions) {
    if (key === activeProjectId) continue;
    const list = sessions[key];
    if (!list) continue;
    const found = list.find((s) => s.id === activeSessionId);
    if (found) return found;
  }
  return undefined;
}

// ── Slice ────────────────────────────────────────────────────────────

export const projectSlice = createSlice({
  name: 'project',
  initialState,
  reducers: {
    setActiveProject: (state, action: PayloadAction<string | null>) => {
      if (state.activeProjectId === action.payload) return;
      state.activeProjectId = action.payload;
      // Clear session when switching projects
      state.activeSessionId = null;
      if (action.payload) {
        localStorage.setItem(STORAGE_KEY, action.payload);
        localStorage.removeItem(SESSION_KEY);
      } else {
        localStorage.removeItem(STORAGE_KEY);
        localStorage.removeItem(SESSION_KEY);
      }
    },
    setActiveSession: (state, action: PayloadAction<string | null>) => {
      state.activeSessionId = action.payload;
      if (action.payload) {
        localStorage.setItem(SESSION_KEY, action.payload);
      } else {
        localStorage.removeItem(SESSION_KEY);
      }
    },
    /** Optimistic sidebar bump when the user sends a message (before DB save). */
    touchSessionActivity: (state, action: PayloadAction<{ sessionId: string; updatedAt?: string }>) => {
      patchSessionActivity(state, action.payload.sessionId, action.payload.updatedAt ?? new Date().toISOString());
    },
  },
  extraReducers: (builder) => {
    builder
      // ── Projects ──
      .addCase(fetchProjects.pending, (state) => {
        state.loading = true;
        state.error = null;
      })
      .addCase(fetchProjects.fulfilled, (state, action) => {
        state.loading = false;
        state.projects = action.payload;
        if (state.activeProjectId) {
          const stillExists = state.projects.some((p) => p.id === state.activeProjectId);
          if (!stillExists) {
            const nextProject = state.projects.find((p) => p.id !== '__adhoc_chat__') || state.projects[0];
            state.activeProjectId = nextProject?.id ?? null;
            state.activeSessionId = null;
            if (state.activeProjectId) {
              localStorage.setItem(STORAGE_KEY, state.activeProjectId);
            } else {
              localStorage.removeItem(STORAGE_KEY);
              localStorage.removeItem(SESSION_KEY);
            }
          }
        } else if (state.projects.length > 0) {
          const nextProject = state.projects.find((p) => p.id !== '__adhoc_chat__') || state.projects[0];
          state.activeProjectId = nextProject.id;
          localStorage.setItem(STORAGE_KEY, nextProject.id);
        }
      })
      .addCase(fetchProjects.rejected, (state, action) => {
        state.loading = false;
        state.error = action.payload as string;
      })
      .addCase(createProject.fulfilled, (state, action) => {
        const existing = state.projects.find((p) => p.id === action.payload.id);
        if (!existing) {
          state.projects.unshift(action.payload);
        }
        state.activeProjectId = action.payload.id;
        state.activeSessionId = null;
        localStorage.setItem(STORAGE_KEY, action.payload.id);
        localStorage.removeItem(SESSION_KEY);
      })
      .addCase(createNewProject.fulfilled, (state, action) => {
        const existing = state.projects.find((p) => p.id === action.payload.id);
        if (!existing) {
          state.projects.unshift(action.payload);
        }
        state.activeProjectId = action.payload.id;
        state.activeSessionId = null;
        localStorage.setItem(STORAGE_KEY, action.payload.id);
        localStorage.removeItem(SESSION_KEY);
      })
      .addCase(setProjectPinned.fulfilled, (state, action) => {
        const p = state.projects.find((proj) => proj.id === action.payload.projectId);
        if (p) {
          p.pinned = action.payload.pinned;
          p.pinned_at = action.payload.pinnedAt;
        }
      })
      .addCase(setSessionPinned.fulfilled, (state, action) => {
        const { sessionId, projectId, pinned, pinnedAt } = action.payload;
        const list = state.sessions[projectId];
        if (!list) return;
        const session = list.find((s) => s.id === sessionId);
        if (session) {
          session.pinned = pinned;
          session.pinned_at = pinnedAt;
        }
      })
      .addCase(deleteProject.fulfilled, (state, action) => {
        state.projects = state.projects.filter((p) => p.id !== action.payload);
        delete state.sessions[action.payload];
        if (state.activeProjectId === action.payload) {
          state.activeProjectId = state.projects[0]?.id ?? null;
          state.activeSessionId = null;
          if (state.activeProjectId) {
            localStorage.setItem(STORAGE_KEY, state.activeProjectId);
          } else {
            localStorage.removeItem(STORAGE_KEY);
            localStorage.removeItem(SESSION_KEY);
          }
        }
      })
      .addCase(renameProject.fulfilled, (state, action) => {
        const { projectId, newName } = action.payload;
        const p = state.projects.find((p) => p.id === projectId);
        if (p) p.name = newName;
      })
      // ── Sessions listing ──
      .addCase(fetchProjectSessions.fulfilled, (state, action) => {
        state.sessions[action.payload.projectId] = sortSessionsByActivity(action.payload.sessions);
      })
      // ── Session CRUD ──
      .addCase(createSession.fulfilled, (state, action) => {
        const { projectId, session } = action.payload;
        if (!state.sessions[projectId]) {
          state.sessions[projectId] = [];
        }
        state.sessions[projectId].unshift(session);
        state.activeProjectId = projectId;
        state.activeSessionId = session.id;
        localStorage.setItem(STORAGE_KEY, projectId);
        localStorage.setItem(SESSION_KEY, session.id);
      })
      .addCase(deleteSession.fulfilled, (state, action) => {
        const { sessionId, projectId } = action.payload;
        if (state.sessions[projectId]) {
          state.sessions[projectId] = state.sessions[projectId].filter((s) => s.id !== sessionId);
        }
        if (state.activeSessionId === sessionId) {
          state.activeSessionId = state.sessions[projectId]?.[0]?.id ?? null;
          if (state.activeSessionId) {
            localStorage.setItem(SESSION_KEY, state.activeSessionId);
          } else {
            localStorage.removeItem(SESSION_KEY);
          }
        }
      })
      .addCase(renameSession.fulfilled, (state, action) => {
        const { sessionId, projectId, newTitle } = action.payload;
        if (state.sessions[projectId]) {
          const s = state.sessions[projectId].find((s) => s.id === sessionId);
          if (s) {
            s.title = newTitle;
          }
        }
      });
  },
});


export const {
  setActiveProject,
  setActiveSession,
  touchSessionActivity,
} = projectSlice.actions;
export default projectSlice.reducer;
