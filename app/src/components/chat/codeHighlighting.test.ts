import { describe, expect, it } from 'vitest';
import {
  highlightCode,
  normalizeHighlightSource,
  resolveHighlightLanguage,
} from './codeHighlighting';

describe('normalizeHighlightSource', () => {
  it('strips leading and trailing blank lines from a one-line result', () => {
    expect(normalizeHighlightSource('2\n\n\n')).toBe('2');
    expect(normalizeHighlightSource('\n\n2\n')).toBe('2');
  });

  it('keeps internal blank lines', () => {
    expect(normalizeHighlightSource('a\n\nb\n')).toBe('a\n\nb');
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
  });
});
