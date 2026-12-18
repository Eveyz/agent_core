import { memo, useCallback } from 'react';
import { useSelector } from 'react-redux';
import { useTranslation } from 'react-i18next';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import FolderIcon from 'lucide-react/dist/esm/icons/folder.mjs';
import FolderOpenIcon from 'lucide-react/dist/esm/icons/folder-open.mjs';
import GitBranchIcon from 'lucide-react/dist/esm/icons/git-branch.mjs';
import SparklesIcon from 'lucide-react/dist/esm/icons/sparkles.mjs';
import PenLineIcon from 'lucide-react/dist/esm/icons/pen-line.mjs';
import CompassIcon from 'lucide-react/dist/esm/icons/compass.mjs';
import ListTodoIcon from 'lucide-react/dist/esm/icons/list-todo.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import GitCompareIcon from 'lucide-react/dist/esm/icons/git-compare.mjs';
import BugIcon from 'lucide-react/dist/esm/icons/bug.mjs';
import KeyRoundIcon from 'lucide-react/dist/esm/icons/key-round.mjs';
import ArrowRightIcon from 'lucide-react/dist/esm/icons/arrow-right.mjs';
import { RootState } from '../../store';
import { useAppDispatch } from '../../hooks/useAppDispatch';
import { createProject, selectActiveSessionMeta } from '../../features/project/projectSlice';
import {
  openOnboarding,
  openSettings,
  setActiveTab,
} from '../../features/settings/settingsSlice';
import { selectHasUsableProvider } from '../../features/settings/providerReadiness';
import { useGitBranch } from '../../hooks/useGitBranch';

interface QuickChip {
  id: string;
  icon: typeof SparklesIcon;
  labelKey: string;
  promptKey: string;
  defaultLabel: string;
  defaultPrompt: string;
}

const GENERAL_CHIPS: QuickChip[] = [
  {
    id: 'draft',
    icon: PenLineIcon,
    labelKey: 'chat.emptyState.chips.draftLabel',
    promptKey: 'chat.emptyState.chips.draftPrompt',
    defaultLabel: 'Draft & polish',
    defaultPrompt: 'Help me outline and refine an idea I am working on.',
  },
  {
    id: 'research',
    icon: CompassIcon,
    labelKey: 'chat.emptyState.chips.researchLabel',
    promptKey: 'chat.emptyState.chips.researchPrompt',
    defaultLabel: 'Research & compare',
    defaultPrompt: 'Help me research a topic and summarize the key trade-offs.',
  },
  {
    id: 'plan',
    icon: ListTodoIcon,
    labelKey: 'chat.emptyState.chips.planLabel',
    promptKey: 'chat.emptyState.chips.planPrompt',
    defaultLabel: 'Break down a plan',
    defaultPrompt: 'Help me break down a goal into clear, actionable steps.',
  },
  {
    id: 'analyze',
    icon: FileTextIcon,
    labelKey: 'chat.emptyState.chips.analyzeLabel',
    promptKey: 'chat.emptyState.chips.analyzePrompt',
    defaultLabel: 'Analyze a file',
    defaultPrompt: 'I will share a document or screenshot — help me extract the key takeaways.',
  },
];

const WORKSPACE_CHIPS: QuickChip[] = [
  {
    id: 'explore',
    icon: CompassIcon,
    labelKey: 'chat.emptyState.workspaceChips.exploreLabel',
    promptKey: 'chat.emptyState.workspaceChips.explorePrompt',
    defaultLabel: 'Explore codebase',
    defaultPrompt:
      'Give me a concise overview of this project architecture, key modules, and entry points.',
  },
  {
    id: 'review',
    icon: GitCompareIcon,
    labelKey: 'chat.emptyState.workspaceChips.reviewLabel',
    promptKey: 'chat.emptyState.workspaceChips.reviewPrompt',
    defaultLabel: 'Review git diff',
    defaultPrompt:
      'Inspect the current git diff and review my changes for bugs, edge cases, and regressions.',
  },
  {
    id: 'debug',
    icon: BugIcon,
    labelKey: 'chat.emptyState.workspaceChips.debugLabel',
    promptKey: 'chat.emptyState.workspaceChips.debugPrompt',
    defaultLabel: 'Debug an issue',
    defaultPrompt: 'Help me trace and fix an issue in this repository.',
  },
  {
    id: 'planFeature',
    icon: ListTodoIcon,
    labelKey: 'chat.emptyState.workspaceChips.planFeatureLabel',
    promptKey: 'chat.emptyState.workspaceChips.planFeaturePrompt',
    defaultLabel: 'Plan a feature',
    defaultPrompt:
      'Let us design a clear step-by-step plan for a new feature before modifying files.',
  },
];

function getTimeGreetingKey(): 'morning' | 'afternoon' | 'evening' {
  const hour = new Date().getHours();
  if (hour >= 5 && hour < 12) return 'morning';
  if (hour >= 12 && hour < 18) return 'afternoon';
  return 'evening';
}

export const EmptyState = memo(function EmptyState({
  onSend,
}: {
  onSend: (msg: string) => void;
}) {
  const { t } = useTranslation();
  const dispatch = useAppDispatch();
  const providerReady = useSelector(selectHasUsableProvider);
  const activeProjectId = useSelector((state: RootState) => state.project.activeProjectId);
  const activeProjectName = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.name : undefined;
  });
  const activeProjectPath = useSelector((state: RootState) => {
    const id = state.project.activeProjectId;
    return id ? state.project.projects.find((p) => p.id === id)?.path : undefined;
  });
  const activeSessionCwd = useSelector((state: RootState) => selectActiveSessionMeta(state)?.cwd);

  const isWorkspaceProject = Boolean(
    activeProjectName !== undefined && activeProjectId && activeProjectId !== '__adhoc_chat__',
  );
  const effectivePath = isWorkspaceProject
    ? activeSessionCwd || activeProjectPath
    : undefined;
  const { activeBranch, isGitRepo } = useGitBranch(effectivePath);

  const greetingKey = getTimeGreetingKey();
  const greetingText = t(`chat.emptyState.greetings.${greetingKey}`, {
    defaultValue:
      greetingKey === 'morning'
        ? 'Good morning'
        : greetingKey === 'afternoon'
          ? 'Good afternoon'
          : 'Good evening',
  });

  const handleOpenFolder = useCallback(async () => {
    try {
      const selected = await openDialog({ directory: true, multiple: false });
      if (selected && typeof selected === 'string') {
        void dispatch(createProject(selected));
      }
    } catch {
      // Ignore if dialog plugin is unavailable outside Tauri
    }
  }, [dispatch]);

  const handleStartSetup = useCallback(() => {
    dispatch(openOnboarding());
  }, [dispatch]);

  const handleOpenProviderSettings = useCallback(() => {
    dispatch(setActiveTab('provider'));
    dispatch(openSettings());
  }, [dispatch]);

  const chips = isWorkspaceProject ? WORKSPACE_CHIPS : GENERAL_CHIPS;

  return (
    <div className="empty-state">
      <div className="empty-state-content">
        <div className="empty-state-eyebrow-row">
          {isWorkspaceProject && activeProjectName ? (
            <span className="empty-context-pill" title={effectivePath}>
              <FolderIcon size={12} aria-hidden="true" />
              <span className="empty-context-pill-name">{activeProjectName}</span>
              {isGitRepo && activeBranch && (
                <>
                  <span className="empty-context-sep" aria-hidden="true">·</span>
                  <GitBranchIcon size={11} aria-hidden="true" />
                  <span className="empty-context-branch">{activeBranch}</span>
                </>
              )}
            </span>
          ) : (
            <>
              <span className="empty-context-pill">
                <SparklesIcon size={12} aria-hidden="true" />
                <span>{t('chat.emptyState.generalChat', { defaultValue: 'General Chat' })}</span>
              </span>
              <button
                type="button"
                className="empty-context-action"
                onClick={handleOpenFolder}
              >
                <FolderOpenIcon size={12} aria-hidden="true" />
                <span>{t('chat.emptyState.openFolder', { defaultValue: 'Open folder…' })}</span>
              </button>
            </>
          )}
        </div>

        <h1 className="empty-state-title">{greetingText}</h1>

        {!providerReady ? (
          <div className="empty-setup-card" role="region" aria-label={t('onboarding.banner.title', { defaultValue: 'Connect a model provider' })}>
            <div className="empty-setup-card-icon" aria-hidden="true">
              <KeyRoundIcon size={16} />
            </div>
            <div className="empty-setup-card-body">
              <div className="empty-setup-card-title">
                {t('onboarding.banner.title', {
                  defaultValue: 'Connect a model provider to start chatting',
                })}
              </div>
              <div className="empty-setup-card-desc">
                {t('onboarding.banner.desc', {
                  defaultValue:
                    'Add an API key (OpenAI, Anthropic, Gemini, DeepSeek, etc.) or scan local Ollama models.',
                })}
              </div>
            </div>
            <div className="empty-setup-card-actions">
              <button
                type="button"
                className="empty-setup-btn-primary"
                onClick={handleStartSetup}
              >
                <span>{t('onboarding.banner.setupCta', { defaultValue: 'Quick setup' })}</span>
                <ArrowRightIcon size={13} aria-hidden="true" />
              </button>
              <button
                type="button"
                className="empty-setup-btn-ghost"
                onClick={handleOpenProviderSettings}
              >
                {t('onboarding.banner.settingsCta', { defaultValue: 'Provider settings' })}
              </button>
            </div>
          </div>
        ) : (
          <>
            <p className="empty-state-subtitle">
              {isWorkspaceProject && activeProjectName
                ? t('chat.emptyState.subtitleWorkspace', {
                    project: activeProjectName,
                    defaultValue: `Ready to collaborate in ${activeProjectName}.`,
                  })
                : t('chat.emptyState.subtitleGeneral', {
                    defaultValue: 'What would you like to think through or build today?',
                  })}
            </p>

            <div className="empty-chip-row" role="list">
              {chips.map((chip) => {
                const Icon = chip.icon;
                const label = t(chip.labelKey, { defaultValue: chip.defaultLabel });
                const prompt = t(chip.promptKey, { defaultValue: chip.defaultPrompt });
                return (
                  <button
                    key={chip.id}
                    type="button"
                    role="listitem"
                    className="empty-chip"
                    onClick={() => onSend(prompt)}
                  >
                    <Icon size={13} className="empty-chip-icon" aria-hidden="true" />
                    <span>{label}</span>
                  </button>
                );
              })}
            </div>
          </>
        )}
      </div>
    </div>
  );
});
