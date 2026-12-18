import type { HighlighterCore, LanguageRegistration } from 'shiki/core';
import { escapeHtml } from '../../utils/escapeHtml';
import { ByteLruCache, hashCacheKey, utf16Bytes } from '../../utils/byteLruCache';
import { registerMemoryTrimmer } from '../../utils/memoryPressure';

const SHIKI_THEMES = { light: 'vitesse-light', dark: 'vitesse-dark' } as const;

type LangLoader = () => Promise<{ default: LanguageRegistration | LanguageRegistration[] }>;

/**
 * Curated lazy grammar table. Using `shiki/core` + the pure-JS RegExp engine
 * avoids bundling all 220+ Shiki grammars, 60+ themes, and the 622 KB Oniguruma
 * WASM runtime — slashing dist/ size >80% and eliminating WebAssembly RAM overhead.
 */
const LANGUAGE_LOADERS: Record<string, LangLoader> = {
  c: () => import('@shikijs/langs/c'),
  cpp: () => import('@shikijs/langs/cpp'),
  csharp: () => import('@shikijs/langs/csharp'),
  css: () => import('@shikijs/langs/css'),
  diff: () => import('@shikijs/langs/diff'),
  docker: () => import('@shikijs/langs/docker'),
  go: () => import('@shikijs/langs/go'),
  graphql: () => import('@shikijs/langs/graphql'),
  html: () => import('@shikijs/langs/html'),
  ini: () => import('@shikijs/langs/ini'),
  java: () => import('@shikijs/langs/java'),
  javascript: () => import('@shikijs/langs/javascript'),
  json: () => import('@shikijs/langs/json'),
  jsonc: () => import('@shikijs/langs/jsonc'),
  jsx: () => import('@shikijs/langs/jsx'),
  kotlin: () => import('@shikijs/langs/kotlin'),
  lua: () => import('@shikijs/langs/lua'),
  make: () => import('@shikijs/langs/make'),
  markdown: () => import('@shikijs/langs/markdown'),
  nix: () => import('@shikijs/langs/nix'),
  php: () => import('@shikijs/langs/php'),
  proto: () => import('@shikijs/langs/proto'),
  python: () => import('@shikijs/langs/python'),
  ruby: () => import('@shikijs/langs/ruby'),
  rust: () => import('@shikijs/langs/rust'),
  scss: () => import('@shikijs/langs/scss'),
  shellscript: () => import('@shikijs/langs/shellscript'),
  sql: () => import('@shikijs/langs/sql'),
  svelte: () => import('@shikijs/langs/svelte'),
  swift: () => import('@shikijs/langs/swift'),
  toml: () => import('@shikijs/langs/toml'),
  tsx: () => import('@shikijs/langs/tsx'),
  typescript: () => import('@shikijs/langs/typescript'),
  vue: () => import('@shikijs/langs/vue'),
  xml: () => import('@shikijs/langs/xml'),
  yaml: () => import('@shikijs/langs/yaml'),
  zig: () => import('@shikijs/langs/zig'),
};

const LANGUAGE_ALIASES: Record<string, string> = {
  bash: 'shellscript',
  sh: 'shellscript',
  zsh: 'shellscript',
  shell: 'shellscript',
  console: 'shellscript',
  rs: 'rust',
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  py: 'python',
  md: 'markdown',
  yml: 'yaml',
  'c++': 'cpp',
  cc: 'cpp',
  cxx: 'cpp',
  hpp: 'cpp',
  h: 'c',
  cs: 'csharp',
  'c#': 'csharp',
  rb: 'ruby',
  dockerfile: 'docker',
  makefile: 'make',
  mk: 'make',
  protobuf: 'proto',
  gql: 'graphql',
  svg: 'xml',
  patch: 'diff',
  kt: 'kotlin',
};

export function resolveHighlightLanguage(lang: string): string {
  const normalized = (lang || 'plaintext').trim().toLowerCase();
  return LANGUAGE_ALIASES[normalized] ?? normalized;
}

function shikiRenderOptions(lang: string) {
  return {
    lang,
    themes: SHIKI_THEMES,
    defaultColor: false as const,
    colorsRendering: 'css-vars' as const,
  };
}

const ANSI_CSI_REGEX = /[\u001b\u009b][[()#;?]*(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-ORZcf-nqry=><]/g;

/** Normalize CRLF and drop fence padding so a one-line result is not rendered as a tall empty block. */
export function normalizeHighlightSource(code: string): string {
  const normalized = code.includes('\r') ? code.replace(/\r\n/g, '\n') : code;
  return normalized.replace(/^\n+/, '').replace(/\n+$/, '');
}

export function isPlainLanguage(lang: string): boolean {
  const normalized = resolveHighlightLanguage(lang);
  return (
    normalized === 'plaintext'
    || normalized === 'text'
    || normalized === 'txt'
    || normalized === 'output'
    || normalized === 'terminal'
    || normalized === 'log'
    || normalized === 'ansi'
    || normalized === ''
  );
}

function sanitizePlainOutput(code: string): string {
  if (!code.includes('\u001b') && !code.includes('\u009b')) {
    return code;
  }
  return code.replace(ANSI_CSI_REGEX, '');
}

const HTML_CACHE_MAX_BYTES = 8 * 1024 * 1024;
const HTML_CACHE_MAX_ENTRIES = 250;
const MAX_CACHEABLE_CODE_LEN = 32_768;

const htmlCache = new ByteLruCache<string>({
  maxBytes: HTML_CACHE_MAX_BYTES,
  maxEntries: HTML_CACHE_MAX_ENTRIES,
  sizeOf: utf16Bytes,
});

registerMemoryTrimmer((ratio) => {
  htmlCache.trimToRatio(ratio);
});

export function getCodeHighlightCacheStats() {
  return {
    html: htmlCache.stats(),
  };
}

let highlighterPromise: Promise<HighlighterCore> | null = null;

function getShikiHighlighter(): Promise<HighlighterCore> {
  if (!highlighterPromise) {
    highlighterPromise = Promise.all([
      import('shiki/core'),
      import('shiki/engine/javascript'),
      import('@shikijs/themes/vitesse-dark'),
      import('@shikijs/themes/vitesse-light'),
    ]).then(([{ createHighlighterCore }, { createJavaScriptRegexEngine }, dark, light]) =>
      createHighlighterCore({
        themes: [dark.default, light.default],
        langs: [],
        engine: createJavaScriptRegexEngine({ forgiving: true }),
      }),
    );
  }
  return highlighterPromise;
}

const loadingLangs = new Map<string, Promise<void>>();

async function ensureLanguage(highlighter: HighlighterCore, lang: string): Promise<boolean> {
  const canonical = resolveHighlightLanguage(lang);
  if (isPlainLanguage(canonical)) return true;
  if (highlighter.getLoadedLanguages().includes(canonical)) return true;
  const loader = LANGUAGE_LOADERS[canonical];
  if (!loader) return false;

  let inflight = loadingLangs.get(canonical);
  if (!inflight) {
    inflight = loader()
      .then((mod) => highlighter.loadLanguage(mod.default))
      .then(() => undefined)
      .catch(() => undefined);
    loadingLangs.set(canonical, inflight);
  }
  await inflight;
  return highlighter.getLoadedLanguages().includes(canonical);
}

interface HighlightJob {
  code: string;
  lang: string;
  cancelled: boolean;
  resolve: (html: string) => void;
}

const HIGHLIGHT_BATCH_SIZE = 4;
let highlightQueue: HighlightJob[] = [];
let drainScheduled = false;

function plainHtml(code: string): string {
  return `<pre><code>${escapeHtml(sanitizePlainOutput(code))}</code></pre>`;
}

function runDrain(): void {
  drainScheduled = false;
  const batch: HighlightJob[] = [];
  while (highlightQueue.length > 0 && batch.length < HIGHLIGHT_BATCH_SIZE) {
    const job = highlightQueue.shift()!;
    if (!job.cancelled) batch.push(job);
  }
  if (batch.length === 0) return;

  const shikiJobs: HighlightJob[] = [];
  for (const job of batch) {
    if (job.cancelled) continue;
    const code = normalizeHighlightSource(job.code);
    const canonical = resolveHighlightLanguage(job.lang);
    if (isPlainLanguage(canonical) || !LANGUAGE_LOADERS[canonical]) {
      job.resolve(plainHtml(code));
      continue;
    }
    shikiJobs.push(job);
  }
  if (shikiJobs.length === 0) {
    if (highlightQueue.length > 0) scheduleDrain();
    return;
  }

  getShikiHighlighter().then(async (highlighter) => {
    for (const job of shikiJobs) {
      if (job.cancelled) continue;
      const code = normalizeHighlightSource(job.code);
      const canonical = resolveHighlightLanguage(job.lang);
      const cacheKey = code.length <= MAX_CACHEABLE_CODE_LEN ? hashCacheKey(canonical, code) : null;
      try {
        const supported = await ensureLanguage(highlighter, canonical);
        if (job.cancelled) continue;
        const out = supported
          ? highlighter.codeToHtml(code, shikiRenderOptions(canonical))
          : plainHtml(code);
        if (cacheKey) htmlCache.set(cacheKey, out);
        job.resolve(out);
      } catch (error) {
        console.error('Shiki highlighting error:', error);
        job.resolve(plainHtml(code));
      }
    }
    if (highlightQueue.length > 0) scheduleDrain();
  });
}

function scheduleDrain(): void {
  if (drainScheduled) return;
  drainScheduled = true;
  const requestIdle = (globalThis as unknown as {
    requestIdleCallback?: (callback: () => void, options?: { timeout: number }) => number;
  }).requestIdleCallback;
  if (typeof requestIdle === 'function') requestIdle(runDrain, { timeout: 200 });
  else setTimeout(runDrain, 16);
}

export function getCachedHighlightedCode(code: string, lang: string): string | undefined {
  const normalizedCode = normalizeHighlightSource(code);
  const canonical = resolveHighlightLanguage(lang);
  if (isPlainLanguage(canonical) || !LANGUAGE_LOADERS[canonical]) {
    return plainHtml(normalizedCode);
  }
  if (normalizedCode.length <= MAX_CACHEABLE_CODE_LEN) {
    return htmlCache.get(hashCacheKey(canonical, normalizedCode));
  }
  return undefined;
}

export function highlightCodeCancellable(
  code: string,
  lang: string,
): { promise: Promise<string>; cancel: () => void } {
  const normalizedCode = normalizeHighlightSource(code);
  const canonical = resolveHighlightLanguage(lang);
  if (isPlainLanguage(canonical) || !LANGUAGE_LOADERS[canonical]) {
    return { promise: Promise.resolve(plainHtml(normalizedCode)), cancel: () => {} };
  }
  if (normalizedCode.length <= MAX_CACHEABLE_CODE_LEN) {
    const cached = htmlCache.get(hashCacheKey(canonical, normalizedCode));
    if (cached !== undefined) {
      return { promise: Promise.resolve(cached), cancel: () => {} };
    }
  }
  let jobRef: HighlightJob | null = null;
  const promise = new Promise<string>((resolve) => {
    const job: HighlightJob = {
      code: normalizedCode,
      lang: canonical,
      cancelled: false,
      resolve,
    };
    jobRef = job;
    highlightQueue.push(job);
    scheduleDrain();
  });
  return {
    promise,
    cancel: () => {
      if (jobRef) jobRef.cancelled = true;
    },
  };
}

export function highlightCode(code: string, lang: string): Promise<string> {
  return highlightCodeCancellable(code, lang).promise;
}
