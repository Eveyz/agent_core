import { createSelector } from '@reduxjs/toolkit';

export interface SkillScopeProjectState {
  activeProjectId?: string | null;
  activeSessionId?: string | null;
  projects?: Array<{ id: string; path: string }>;
  sessions?: Record<string, Array<{ id: string; cwd: string }>>;
}

export interface SkillScope {
  sessionId: string | null;
  workspace: string | null;
  scopeKey: string;
}

function findSessionWorkspace(
  sessions: Record<string, Array<{ id: string; cwd: string }>> | undefined,
  activeProjectId: string | null,
  sessionId: string | null,
): string | null {
  if (!sessionId || !sessions) return null;
  if (activeProjectId) {
    const activeList = sessions[activeProjectId];
    if (activeList) {
      for (let i = 0; i < activeList.length; i++) {
        if (activeList[i].id === sessionId) return activeList[i].cwd ?? null;
      }
    }
  }
  for (const [pid, list] of Object.entries(sessions)) {
    if (pid === activeProjectId) continue;
    for (let i = 0; i < list.length; i++) {
      if (list[i].id === sessionId) return list[i].cwd ?? null;
    }
  }
  return null;
}

/** Match the exact cwd selection used by Run creation. */
export function resolveSkillScope(project?: SkillScopeProjectState): SkillScope {
  const sessionId = project?.activeSessionId ?? null;
  const activeProjectId = project?.activeProjectId ?? null;
  const sessionWorkspace = findSessionWorkspace(project?.sessions, activeProjectId, sessionId);
  let projectWorkspace: string | null = null;
  if (activeProjectId && project?.projects) {
    for (let i = 0; i < project.projects.length; i++) {
      if (project.projects[i].id === activeProjectId) {
        projectWorkspace = project.projects[i].path ?? null;
        break;
      }
    }
  }
  const workspace = sessionWorkspace ?? (sessionId ? null : projectWorkspace);
  return {
    sessionId,
    workspace,
    scopeKey: sessionWorkspace ?? sessionId ?? projectWorkspace ?? activeProjectId ?? '__global__',
  };
}

/** Memoized primitive scope key selector — avoids flattening sessions on every Redux dispatch. */
export const selectSkillScopeKey = createSelector(
  [
    (state: { project?: SkillScopeProjectState }) => state.project?.activeSessionId,
    (state: { project?: SkillScopeProjectState }) => state.project?.activeProjectId,
    (state: { project?: SkillScopeProjectState }) => state.project?.sessions,
    (state: { project?: SkillScopeProjectState }) => state.project?.projects,
  ],
  (activeSessionId, activeProjectId, sessions, projects) =>
    resolveSkillScope({ activeSessionId, activeProjectId, sessions, projects }).scopeKey,
);
