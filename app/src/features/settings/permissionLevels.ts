import type { ComponentType } from 'react';
import ShieldIcon from 'lucide-react/dist/esm/icons/shield.mjs';
import ShieldAlertIcon from 'lucide-react/dist/esm/icons/shield-alert.mjs';
import ShieldCheckIcon from 'lucide-react/dist/esm/icons/shield-check.mjs';
import CodeIcon from 'lucide-react/dist/esm/icons/code.mjs';
import UnlockIcon from 'lucide-react/dist/esm/icons/unlock.mjs';

export type PermissionPresetId = 'strict' | 'standard' | 'developer' | 'permissive' | 'yolo';
export type PermissionLevelId = PermissionPresetId | 'custom';
export type PermissionTone = 'safe' | 'default' | 'warn' | 'danger';

export interface PermissionPreset {
  id: PermissionPresetId;
  name: string;
  shortLabel: string;
  description: string;
  shortDescription: string;
  labelKey: string;
  shortLabelKey: string;
  descKey: string;
  icon: ComponentType<{ size?: number; className?: string }>;
  mode: string;
  auto_allow_up_to: string | undefined;
  tone: PermissionTone;
}

export const PERMISSION_LEVELS: PermissionPreset[] = [
  {
    id: 'strict',
    name: 'Strict',
    shortLabel: 'Strict',
    description:
      'Agent asks for permission for every action. Highest security, lowest autonomy.',
    shortDescription: 'Ask before every action',
    labelKey: 'chat.permissions.levels.strict.label',
    shortLabelKey: 'chat.permissions.levels.strict.short',
    descKey: 'chat.permissions.levels.strict.desc',
    icon: ShieldAlertIcon,
    mode: 'paranoid',
    auto_allow_up_to: undefined,
    tone: 'safe',
  },
  {
    id: 'standard',
    name: 'Standard',
    shortLabel: 'Standard',
    description:
      'Agent can automatically read files and search the web, but asks to execute commands or modify files. High security, medium autonomy.',
    shortDescription: 'Auto-read files; ask before edits or commands',
    labelKey: 'chat.permissions.levels.standard.label',
    shortLabelKey: 'chat.permissions.levels.standard.short',
    descKey: 'chat.permissions.levels.standard.desc',
    icon: ShieldIcon,
    mode: 'standard',
    auto_allow_up_to: undefined,
    tone: 'default',
  },
  {
    id: 'developer',
    name: 'Developer (Recommended)',
    shortLabel: 'Developer',
    description:
      'Agent automatically executes safe read-only shell commands (ls, pwd, etc), reads files, and searches the web. File modifications or destructive commands still require permission.',
    shortDescription: 'Auto-read & safe read-only shell; ask before edits',
    labelKey: 'chat.permissions.levels.developer.label',
    shortLabelKey: 'chat.permissions.levels.developer.short',
    descKey: 'chat.permissions.levels.developer.desc',
    icon: CodeIcon,
    mode: 'developer',
    auto_allow_up_to: undefined,
    tone: 'default',
  },
  {
    id: 'permissive',
    name: 'Permissive',
    shortLabel: 'Permissive',
    description:
      'Agent automatically modifies files and makes network requests. System commands still prompt. Low security, high autonomy.',
    shortDescription: 'Auto-edit & network; ask before system commands',
    labelKey: 'chat.permissions.levels.permissive.label',
    shortLabelKey: 'chat.permissions.levels.permissive.short',
    descKey: 'chat.permissions.levels.permissive.desc',
    icon: ShieldCheckIcon,
    mode: 'permissive',
    auto_allow_up_to: undefined,
    tone: 'warn',
  },
  {
    id: 'yolo',
    name: 'YOLO',
    shortLabel: 'YOLO',
    description: 'Everything is allowed. No prompts ever. Use at your own risk.',
    shortDescription: 'Allow everything without prompts',
    labelKey: 'chat.permissions.levels.yolo.label',
    shortLabelKey: 'chat.permissions.levels.yolo.short',
    descKey: 'chat.permissions.levels.yolo.desc',
    icon: UnlockIcon,
    mode: 'yolo',
    auto_allow_up_to: undefined,
    tone: 'danger',
  },
];

export function resolveActivePermissionLevel(
  mode?: string | null,
  autoAllowUpTo?: string | null,
): PermissionLevelId {
  const normMode = (mode ?? 'standard').trim().toLowerCase();
  const normAuto = autoAllowUpTo?.trim().toLowerCase() || undefined;

  if (
    (normMode === 'developer' && (!normAuto || normAuto === 'readonly')) ||
    (normMode === 'standard' && normAuto === 'readonly')
  ) {
    return 'developer';
  }

  const matched = PERMISSION_LEVELS.find(
    (level) => level.mode === normMode && level.auto_allow_up_to === normAuto,
  );
  return matched?.id ?? 'custom';
}
