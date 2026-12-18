import { useEffect, useCallback } from 'react';
import { useSelector } from 'react-redux';
import { useAppDispatch } from './useAppDispatch';
import { RootState } from '../store';
import { fetchSkills } from '../features/chat/chatSlice';
import { selectSkillScopeKey } from '../features/chat/skillScope';

import type { SkillManifest } from '../features/chat/types';

const EMPTY_SKILLS: SkillManifest[] = [];

export function useSkills() {
  const dispatch = useAppDispatch();
  const skillsCache = useSelector((state: RootState) => state.chat.skillsCache);
  const scopeKey = useSelector(selectSkillScopeKey);
  const scopedCache = skillsCache?.scopeKey === scopeKey ? skillsCache : null;

  useEffect(() => {
    if (!scopedCache || Date.now() - scopedCache.loadedAt > 25000) {
      void dispatch(fetchSkills());
    }
  }, [dispatch, scopedCache, scopeKey]);

  const refresh = useCallback(
    (opts?: { force?: boolean }) => dispatch(fetchSkills(opts?.force ? { force: true } : undefined)),
    [dispatch],
  );

  /** Rescan disk in one IPC — `get_skills(force: true)` reloads the backend skill manager atomically. */
  const refreshFromDisk = useCallback(
    () => dispatch(fetchSkills({ force: true })),
    [dispatch],
  );

  return {
    skills: scopedCache?.skills ?? EMPTY_SKILLS,
    loadedAt: scopedCache?.loadedAt ?? null,
    loading: !scopedCache,
    refresh,
    refreshFromDisk,
  };
}
