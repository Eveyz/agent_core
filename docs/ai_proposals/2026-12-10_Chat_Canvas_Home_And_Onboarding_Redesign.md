# Chat Canvas Cleanup, Home Screen Redesign & New User Onboarding Proposal

**Date:** 2026-12-10  
**Status:** Implemented (2026-12-10)  

---

## 1. Problem Analysis (Current Experience & Cold-Start Audit)

### 1.1 Background Visual Noise Hurts Readability
- `App.tsx` unconditionally renders `<CosmicBackground />` behind the entire `activeView === "chat"` canvas — painting 4 radial nebula glows (`.cosmic-glow-1..4`) and a full-viewport SVG dot pattern (`.star-field`) directly behind every conversation paragraph.
- During active reading, gray starfield dots sit behind/between prose lines and reduce legibility across both dark and light themes.
- `SessionLoader` (`App.tsx`) also renders the spinning `.solar-system` + `.star-field` whenever switching sessions.

### 1.2 Generic, Hardcoded Home / Empty State
- `EmptyState.tsx` renders a large animated solar system (`120×120px`) plus `"What can I help you build?"` and 4 hardcoded Rust/`agent_core`-specific prompt cards (e.g. *"Refactor error handling to use thiserror and anyhow consistently"*, *"Write comprehensive unit tests for the permission module"*).
- The empty state does not adapt to whether the user is in general chat (`__adhoc_chat__`) vs. inside a real code workspace project.

### 1.3 Brand-New User Cold-Start Friction Audit
Simulating a brand-new user launching the app with no `~/.agverse/config.toml`:
1. **Silent empty-key trap**: `load_or_init_default` creates `providers.default` (`https://api.openai.com/v1`, `gpt-4o-mini`, **`api_key = ""`**). The composer displays a seemingly valid model (`default`), with zero hint that no API key exists. Sending the first message immediately fails with raw `HTTP 401 invalid_api_key`.
2. **Setup overload without hierarchy**: Settings exposes 6 tabs (`General`, `Provider`, `Memory`, `MCP`, `Skills`, `Permissions`) plus `Projects`, `Agents`, `Workflows`, and `Schedules` — without distinguishing what is required for message #1 vs. optional power-user features.
3. **No local-model or quick-preset entry on arrival**: Despite having 15 built-in provider presets and live model discovery (`list_provider_presets`, `discover_provider_models`, `test_provider_connection`), a new user must manually hunt down Settings → Provider to find them.
4. **Workspace context ambiguity**: Users cannot tell at a glance on the empty home screen whether they are in general chat or attached to a local folder / git branch.

---

## 2. Proposed Redesign

### 2.1 Distraction-Free Reading Canvas
- Remove `<CosmicBackground />` (nebula glows + `.star-field` dots) from the chat view completely so active conversations sit on a pure, crisp `var(--bg-app)` reading surface.
- Replace `SessionLoader`'s solar system with a quiet, minimal centered spinner + status line.
- Keep zero decorative dots or animated planets behind prose in all theme presets (light & dark).

### 2.2 New Home Screen (Context-Aware Empty State)
Replace the solar-system splash with a calm editorial layout aligned with Warm Paper typography and the redesigned Google-style composer:
- **Subtle context eyebrow**:
  - Workspace project active → compact pill showing folder name + active git branch (e.g., `📁 agent_core · main`).
  - General chat (`__adhoc_chat__`) → subtle `"General Chat"` pill with a quiet `"Open folder…"` shortcut.
- **Time-aware editorial greeting**: e.g., `"Good evening"` / `"晚上好"` in `var(--font-display)` (clean typography, no spinning graphic).
- **Context-aware starter prompts** (dynamic, never hardcoded to Rust `agent_core` internals):
  - **General Chat mode**: concise universal tasks (brainstorm/write, analyze a file or image, break down a plan, research & compare).
  - **Project Workspace mode**: language-agnostic engineering tasks (explore repo architecture, review current git diff, debug an issue, plan a feature).
- **Dismissible progressive quick-tips strip** (only for newer setups, never intrusive for power users): quick shortcuts to open a project, connect MCP tools, or customize appearance/permissions.

### 2.3 Frictionless 2-Step New User Onboarding
Separate configuration into **Must-Have (Step 1)**, **Helpful Defaults (Step 2, skippable)**, and **Progressive Later** (Memory / MCP / Skills / Agents / Workflows / Schedules stay out of onboarding):

- **Trigger logic (zero disruption to existing users)**:
  - Automatically enters Onboarding only when **no provider has a usable credential** (no non-empty `api_key`, and no configured local Ollama / LM Studio provider) AND user hasn't dismissed onboarding for this session.
  - Existing configured users never see onboarding automatically, and we expose a `"Run setup guide"` / `"重新体验引导"` button in `Settings > General` for easy testing or re-running.

- **Step 1 — Connect a Model Provider (~20s, Required)**:
  - Reuses existing `list_provider_presets`, `discover_provider_models`, and `test_provider_connection` Tauri commands.
  - Popular provider grid (OpenAI, Anthropic, Google Gemini, DeepSeek, OpenRouter, Zhipu GLM, Alibaba DashScope, Ollama local scan + "More / Custom").
  - Single-screen flow: pick provider → paste API key (or scan local Ollama) → click **"Connect & fetch models"** → auto-selects recommended default model + removes the empty placeholder `default` scaffold provider cleanly.

- **Step 2 — Quick Preferences (~10s, Optional / 1-click Skip)**:
  - Choose default **Permission level** (cards/pills for `Standard`, `Developer (Recommended)`, `Strict`, `Permissive`, noting it can be switched anytime in the chat toolbar).
  - Optional **"Open a project folder"** button (or start in General Chat).
  - Language (`EN / 中文`) & Appearance (`System / Light / Dark`) quick toggles in the header.
  - Primary CTA: **"Start chatting →"** → lands directly on the new clean Home screen with composer focused.

- **Empty-Key Guardrail**:
  - If a user skips Step 1 without connecting a provider, show a calm inline setup banner above/inside the empty state (`Connect a model provider to start chatting` + `[Set up provider]`) and intercept send attempts cleanly instead of firing a doomed `HTTP 401`.

---

## 3. Implementation Scope (When Approved)
- **Backend (`core` / `src-tauri`)**: Minimal or zero new commands needed — reuses `list_provider_presets`, `discover_provider_models`, `test_provider_connection`, `save_config`, `set_permission_level`. (Optionally detect env vars like `ANTHROPIC_API_KEY` / `DEEPSEEK_API_KEY` / `GEMINI_API_KEY` or running Ollama on first check.)
- **Frontend (`app/src`)**:
  - Remove `<CosmicBackground />` usage in `App.tsx` and simplify `SessionLoader`.
  - Redesign `EmptyState.tsx` + `empty-state.css` (context-aware greeting, workspace eyebrow, dynamic prompts, zero solar system).
  - Add `OnboardingView.tsx` + `onboarding.css` + `hasConfiguredProvider(config)` helper.
  - Add `"Replay setup guide"` button in `GeneralTab.tsx`.
  - Update `en.json` & `zh.json` and add unit tests (`OnboardingView.test.tsx`, `EmptyState.test.tsx`).
