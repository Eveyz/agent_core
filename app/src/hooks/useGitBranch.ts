import { useState, useEffect, useCallback, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';

interface GitBranchInfo {
  branches: string[];
  active: string;
}

interface BranchSnapshot {
  branches: string[];
  activeBranch: string;
  branchError: string;
  isGitRepo: boolean;
}

const EMPTY_SNAPSHOT: BranchSnapshot = {
  branches: [],
  activeBranch: '',
  branchError: '',
  isGitRepo: false,
};

// Module-level per-path cache + in-flight dedup + pub/sub so simultaneous
// callers (e.g. EmptyState & ChatInput) fire 1 IPC and stay synced on switch.
const branchCache = new Map<string, BranchSnapshot>();
const branchInFlight = new Map<string, Promise<BranchSnapshot>>();
const branchListeners = new Map<string, Set<(snap: BranchSnapshot) => void>>();

function notifyBranchListeners(path: string, snap: BranchSnapshot) {
  branchCache.set(path, snap);
  const listeners = branchListeners.get(path);
  if (!listeners) return;
  for (const fn of listeners) fn(snap);
}

function fetchBranchesDedup(path: string): Promise<BranchSnapshot> {
  const existing = branchInFlight.get(path);
  if (existing) return existing;
  const req = invoke<GitBranchInfo>('list_git_branches', { path })
    .then(
      (info): BranchSnapshot => ({
        branches: info.branches,
        activeBranch: info.active,
        branchError: '',
        isGitRepo: true,
      }),
    )
    .catch(
      (e): BranchSnapshot => ({
        branches: [],
        activeBranch: '',
        branchError: String(e),
        isGitRepo: false,
      }),
    )
    .then((snap) => {
      notifyBranchListeners(path, snap);
      return snap;
    })
    .finally(() => {
      branchInFlight.delete(path);
    });
  branchInFlight.set(path, req);
  return req;
}

export function useGitBranch(projectPath: string | undefined) {
  const [snapshot, setSnapshot] = useState<BranchSnapshot>(() =>
    projectPath ? (branchCache.get(projectPath) ?? EMPTY_SNAPSHOT) : EMPTY_SNAPSHOT,
  );
  const [showBranchDropdown, setShowBranchDropdown] = useState(false);
  const branchDropdownRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!projectPath) {
      setSnapshot(EMPTY_SNAPSHOT);
      return;
    }

    let cancelled = false;
    const cached = branchCache.get(projectPath);
    setSnapshot(cached ?? EMPTY_SNAPSHOT);

    let set = branchListeners.get(projectPath);
    if (!set) {
      set = new Set();
      branchListeners.set(projectPath, set);
    }
    const onUpdate = (next: BranchSnapshot) => {
      if (!cancelled) setSnapshot(next);
    };
    set.add(onUpdate);

    void fetchBranchesDedup(projectPath);

    return () => {
      cancelled = true;
      const listeners = branchListeners.get(projectPath);
      listeners?.delete(onUpdate);
      if (listeners && listeners.size === 0) {
        branchListeners.delete(projectPath);
      }
    };
  }, [projectPath]);

  useEffect(() => {
    function handleClick(e: MouseEvent) {
      if (branchDropdownRef.current && !branchDropdownRef.current.contains(e.target as Node)) {
        setShowBranchDropdown(false);
      }
    }
    if (showBranchDropdown) {
      document.addEventListener('mousedown', handleClick);
      return () => document.removeEventListener('mousedown', handleClick);
    }
  }, [showBranchDropdown]);

  const handleSwitchBranch = useCallback(
    async (branch: string) => {
      if (!projectPath || branch === snapshot.activeBranch) {
        setShowBranchDropdown(false);
        return;
      }
      try {
        await invoke('switch_git_branch', { path: projectPath, branch });
        notifyBranchListeners(projectPath, {
          ...snapshot,
          activeBranch: branch,
          branchError: '',
        });
      } catch (e) {
        setSnapshot((prev) => ({ ...prev, branchError: String(e) }));
      }
      setShowBranchDropdown(false);
    },
    [projectPath, snapshot],
  );

  return {
    branches: snapshot.branches,
    activeBranch: snapshot.activeBranch,
    branchError: snapshot.branchError,
    isGitRepo: snapshot.isGitRepo,
    showBranchDropdown,
    setShowBranchDropdown,
    branchDropdownRef,
    handleSwitchBranch,
  };
}
