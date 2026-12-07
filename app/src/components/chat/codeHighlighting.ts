import type { HighlighterCore, LanguageRegistration, TokensResult } from 'shiki/core';

export const CORE_LANGS = [
  'rust', 'typescript', 'javascript', 'python', 'json', 'bash',
  'toml', 'yaml', 'html', 'css', 'sql', 'markdown',
] as const;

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

/** Drop fence padding so a one-line result is not rendered as a tall empty block. */
export function normalizeHighlightSource(code: string): string {
  return code.replace(/^\n+/, '').replace(/\n+$/, '');
}

function isPlainLanguage(lang: string): boolean {
  const normalized = resolveHighlightLanguage(lang);
  return normalized === 'plaintext' || normalized === 'text' || normalized === '';
}

const MAX_CACHE_ENTRIES = 200;
const MAX_CACHEABLE_CODE_LEN = 32_768;
const htmlCache = new Map<string, string>();
const tokensCache = new Map<string, TokensResult>();

function cacheGet<T>(cache: Map<string, T>, key: string): T | undefined {
  const hit = cache.get(key);
  if (hit !== undefined) {
    // Refresh recency for LRU eviction.
    cache.delete(key);
    cache.set(key, hit);
  }
  return hit;
}

function cacheSet<T>(cache: Map<string, T>, key: string, value: T): void {
  if (cache.has(key)) {
    cache.delete(key);
  } else if (cache.size >= MAX_CACHE_ENTRIES) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
  cache.set(key, value);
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

type HighlightJob =
  | { format: 'html'; code: string; lang: string; resolve: (html: string) => void }
  | { format: 'tokens'; code: string; lang: string; resolve: (tokens: TokensResult) => void };

const HIGHLIGHT_BATCH_SIZE = 4;
let highlightQueue: HighlightJob[] = [];
let drainScheduled = false;

function escapeHtml(code: string): string {
  return code.replace(/[&<>"']/g, (character) => ({
    '&': '&amp;',
    '<': '&lt;',
    '>': '&gt;',
    '"': '&quot;',
    "'": '&#039;',
  })[character] ?? character);
}

function plainHtml(code: string): string {
  return `<pre><code>${escapeHtml(code)}</code></pre>`;
}

function plainTokens(code: string): TokensResult {
  return {
    bg: 'transparent',
    fg: 'inherit',
    tokens: code.split('\n').map((line) => [{ content: line, offset: 0 }]),
  };
}

function runDrain(): void {
  drainScheduled = false;
  const batch = highlightQueue.splice(0, HIGHLIGHT_BATCH_SIZE);
  if (batch.length === 0) return;

  const shikiJobs: HighlightJob[] = [];
  for (const job of batch) {
    const code = normalizeHighlightSource(job.code);
    const canonical = resolveHighlightLanguage(job.lang);
    if (isPlainLanguage(canonical) || !LANGUAGE_LOADERS[canonical]) {
      if (job.format === 'html') job.resolve(plainHtml(code));
      else job.resolve(plainTokens(code));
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
      const code = normalizeHighlightSource(job.code);
      const canonical = resolveHighlightLanguage(job.lang);
      const cacheKey = code.length <= MAX_CACHEABLE_CODE_LEN ? `${canonical}\0${code}` : null;
      try {
        const supported = await ensureLanguage(highlighter, canonical);
        if (job.format === 'html') {
          const out = supported
            ? highlighter.codeToHtml(code, shikiRenderOptions(canonical))
            : plainHtml(code);
          if (cacheKey) cacheSet(htmlCache, cacheKey, out);
          job.resolve(out);
        } else {
          const out = supported
            ? highlighter.codeToTokens(code, shikiRenderOptions(canonical))
            : plainTokens(code);
          if (cacheKey) cacheSet(tokensCache, cacheKey, out);
          job.resolve(out);
        }
      } catch (error) {
        console.error('Shiki highlighting error:', error);
        if (job.format === 'html') job.resolve(plainHtml(code));
        else job.resolve(plainTokens(code));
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
    return cacheGet(htmlCache, `${canonical}\0${normalizedCode}`);
  }
  return undefined;
}

export function getCachedHighlightedTokens(code: string, lang: string): TokensResult | undefined {
  const normalizedCode = normalizeHighlightSource(code);
  const canonical = resolveHighlightLanguage(lang);
  if (normalizedCode.length <= MAX_CACHEABLE_CODE_LEN) {
    return cacheGet(tokensCache, `${canonical}\0${normalizedCode}`);
  }
  return undefined;
}

export function highlightCode(code: string, lang: string): Promise<string> {
  const normalizedCode = normalizeHighlightSource(code);
  const canonical = resolveHighlightLanguage(lang);
  if (normalizedCode.length <= MAX_CACHEABLE_CODE_LEN) {
    const cached = cacheGet(htmlCache, `${canonical}\0${normalizedCode}`);
    if (cached !== undefined) return Promise.resolve(cached);
  }
  return new Promise<string>((resolve) => {
    highlightQueue.push({ format: 'html', code: normalizedCode, lang: canonical, resolve });
    scheduleDrain();
  });
}

export function highlightCodeTokens(code: string, lang: string): Promise<TokensResult> {
  const normalizedCode = normalizeHighlightSource(code);
  const canonical = resolveHighlightLanguage(lang);
  if (normalizedCode.length <= MAX_CACHEABLE_CODE_LEN) {
    const cached = cacheGet(tokensCache, `${canonical}\0${normalizedCode}`);
    if (cached !== undefined) return Promise.resolve(cached);
  }
  return new Promise<TokensResult>((resolve) => {
    highlightQueue.push({ format: 'tokens', code: normalizedCode, lang: canonical, resolve });
    scheduleDrain();
  });
}
