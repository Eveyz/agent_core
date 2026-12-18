import { describe, expect, it } from 'vitest';
import {
  getCachedHighlightedCode,
  getCodeHighlightCacheStats,
  highlightCode,
  highlightCodeCancellable,
  isPlainLanguage,
  normalizeHighlightSource,
  resolveHighlightLanguage,
} from './codeHighlighting';

describe('normalizeHighlightSource', () => {
  it('strips leading and trailing blank lines from a one-line result', () => {
    expect(normalizeHighlightSource('2\n\n\n')).toBe('2');
    expect(normalizeHighlightSource('\n\n2\n')).toBe('2');
  });

  it('normalizes CRLF line endings while preserving internal blank lines and leading spaces', () => {
    expect(normalizeHighlightSource('\r\n  === A* ===\r\n\r\n  ...#..\r\n')).toBe(
      '  === A* ===\n\n  ...#..',
    );
  });

  it('keeps internal blank lines', () => {
    expect(normalizeHighlightSource('a\n\nb\n')).toBe('a\n\nb');
  });
});

describe('terminal & plain output handling', () => {
  it('treats plaintext/output/terminal/log/ansi as plain terminal output', () => {
    for (const lang of ['plaintext', 'text', 'txt', 'output', 'terminal', 'log', 'ansi', '']) {
      expect(isPlainLanguage(lang)).toBe(true);
    }
    expect(isPlainLanguage('rust')).toBe(false);
  });

  it('strips raw ANSI escape codes in plain terminal blocks while preserving characters', () => {
    const html = getCachedHighlightedCode('\u001b[32m=== A* ===\u001b[0m\n### .#.##.*', 'terminal');
    expect(html).toBe('<pre><code>=== A* ===\n### .#.##.*</code></pre>');
  });
});

describe('resolveHighlightLanguage & fine-grained JS engine', () => {
  it('normalizes common shell and language aliases', () => {
    expect(resolveHighlightLanguage('bash')).toBe('shellscript');
    expect(resolveHighlightLanguage('sh')).toBe('shellscript');
    expect(resolveHighlightLanguage('rs')).toBe('rust');
    expect(resolveHighlightLanguage('TS')).toBe('typescript');
    expect(resolveHighlightLanguage('py')).toBe('python');
  });

  it('highlights rust via pure-JS engine and serves repeat calls from LRU cache', async () => {
    const first = await highlightCode('fn main() {}', 'rs');
    expect(first).toContain('shiki');
    expect(first).toContain('main');
    const second = await highlightCode('fn main() {}', 'rust');
    expect(second).toBe(first);
    expect(getCodeHighlightCacheStats().html.bytes).toBeGreaterThan(0);
  });

  it('supports cancelling queued highlight jobs before drain', () => {
    const job = highlightCodeCancellable('const cancelled = 12345;', 'typescript');
    expect(() => job.cancel()).not.toThrow();
  });
});
