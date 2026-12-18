import React, { memo, useState, useEffect, useMemo } from 'react';
import CheckIcon from 'lucide-react/dist/esm/icons/check.mjs';
import CopyIcon from 'lucide-react/dist/esm/icons/copy.mjs';
import WrapTextIcon from 'lucide-react/dist/esm/icons/wrap-text.mjs';
import { useCopyFeedback } from '../../hooks/useCopyFeedback';
import {
  getCachedHighlightedCode,
  highlightCodeCancellable,
  isPlainLanguage,
  normalizeHighlightSource,
} from './codeHighlighting';

// Language display name mapping
const LANGUAGE_NAMES: Record<string, string> = {
  rust: 'Rust',
  python: 'Python',
  javascript: 'JavaScript',
  typescript: 'TypeScript',
  json: 'JSON',
  toml: 'TOML',
  yaml: 'YAML',
  yml: 'YAML',
  html: 'HTML',
  css: 'CSS',
  sql: 'SQL',
  bash: 'Bash',
  sh: 'Shell',
  shell: 'Shell',
  powershell: 'PowerShell',
  ps1: 'PowerShell',
  pwsh: 'PowerShell',
  c: 'C',
  cpp: 'C++',
  'c++': 'C++',
  java: 'Java',
  go: 'Go',
  golang: 'Go',
  ruby: 'Ruby',
  php: 'PHP',
  swift: 'Swift',
  kotlin: 'Kotlin',
  scala: 'Scala',
  r: 'R',
  lua: 'Lua',
  perl: 'Perl',
  elixir: 'Elixir',
  erlang: 'Erlang',
  haskell: 'Haskell',
  clojure: 'Clojure',
  dart: 'Dart',
  protobuf: 'Protocol Buffer',
  proto: 'Protocol Buffer',
  xml: 'XML',
  markdown: 'Markdown',
  md: 'Markdown',
  makefile: 'Makefile',
  make: 'Makefile',
  cmake: 'CMake',
  dockerfile: 'Dockerfile',
  docker: 'Dockerfile',
  diff: 'Diff',
  'git-commit': 'Git Commit',
  git: 'Git',
  ini: 'INI',
  cfg: 'INI',
  conf: 'INI',
  plaintext: 'Plain Text',
  text: 'Plain Text',
  txt: 'Plain Text',
  output: 'Output',
  terminal: 'Terminal',
  ansi: 'Terminal',
  log: 'Log',
};

interface CodeBlockProps {
  code: string;
  language: string;
  className?: string;
}

export const CodeBlock: React.FC<CodeBlockProps> = memo(function CodeBlock({ code, language, className = '' }) {
  const displayCode = useMemo(() => normalizeHighlightSource(code), [code]);
  const lang = language.toLowerCase() || 'plaintext';
  const cachedHtml = useMemo(() => getCachedHighlightedCode(displayCode, lang), [displayCode, lang]);
  const requestKey = `${lang}:${displayCode}`;

  const [asyncResult, setAsyncResult] = useState<{ key: string; html: string } | null>(null);
  const [wrapLines, setWrapLines] = useState(false);
  const { copied, copy } = useCopyFeedback(2000);
  const isTerminalOutput = isPlainLanguage(lang);

  useEffect(() => {
    if (cachedHtml !== undefined) return;
    let mounted = true;
    const job = highlightCodeCancellable(displayCode, lang);
    job.promise.then((html) => {
      if (mounted) {
        setAsyncResult({ key: requestKey, html });
      }
    });

    return () => {
      mounted = false;
      job.cancel();
    };
  }, [cachedHtml, displayCode, lang, requestKey]);

  const highlightedCode =
    cachedHtml ?? (asyncResult?.key === requestKey ? asyncResult.html : null);
  const loading = highlightedCode === null;

  const handleCopy = () => {
    void copy(displayCode);
  };

  const displayName = LANGUAGE_NAMES[language.toLowerCase()] || language || 'Plain Text';
  const contentClassName = `code-block-content${wrapLines ? ' is-wrapping' : ''}`;

  const headerActions = (
    <div className="code-block-actions">
      <button
        type="button"
        className="code-block-copy-btn"
        onClick={() => setWrapLines((w) => !w)}
        title={wrapLines ? 'Unwrap lines' : 'Wrap lines'}
        aria-label={wrapLines ? 'Unwrap lines' : 'Wrap lines'}
        aria-pressed={wrapLines}
        data-active={wrapLines || undefined}
      >
        <WrapTextIcon size={14} />
      </button>
      <button
        type="button"
        className="code-block-copy-btn"
        onClick={handleCopy}
        title={copied ? 'Copied' : 'Copy'}
        aria-label={copied ? 'Copied' : 'Copy'}
      >
        {copied ? <CheckIcon size={14} color="var(--success)" /> : <CopyIcon size={14} />}
      </button>
    </div>
  );

  if (loading) {
    return (
      <div
        className={`code-block-wrapper ${className}`}
        data-highlight-loading="true"
        data-terminal={isTerminalOutput ? 'true' : undefined}
      >
        <div className="code-block-header">
          <span className="code-block-language">{displayName}</span>
          {headerActions}
        </div>
        <div className={contentClassName}>
          <pre><code>{displayCode}</code></pre>
        </div>
      </div>
    );
  }

  return (
    <div
      className={`code-block-wrapper ${className}`}
      data-highlight-loading="false"
      data-terminal={isTerminalOutput ? 'true' : undefined}
    >
      <div className="code-block-header">
        <span className="code-block-language">{displayName}</span>
        {headerActions}
      </div>
      <div
        className={contentClassName}
        dangerouslySetInnerHTML={{ __html: highlightedCode }}
      />
    </div>
  );
});
