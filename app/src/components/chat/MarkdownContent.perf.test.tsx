// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { describe, expect, it } from 'vitest';
import { MarkdownContent } from './MarkdownContent';

const perfEnabled = (
  globalThis as typeof globalThis & { process?: { env?: Record<string, string | undefined> } }
).process?.env?.RUN_MARKDOWN_PERF === '1';

describe.runIf(perfEnabled)('MarkdownContent streaming frame benchmark', () => {
  it('keeps representative incremental renders within a 60 Hz frame at p95', () => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    const container = document.createElement('div');
    document.body.appendChild(container);
    const root = createRoot(container);
    const paragraph = [
      'Streaming **markdown** with [links](https://example.com), `inline code`,',
      'and enough prose to model a realistic answer without one giant active block.',
      '',
    ].join('\n');
    const finalMessage = paragraph.repeat(170);
    const samples: number[] = [];

    for (let end = 64; end <= finalMessage.length; end += 64) {
      const started = performance.now();
      act(() => {
        root.render(
          <MarkdownContent
            content={finalMessage.slice(0, end)}
            className="assistant-msg"
            isStreaming
          />,
        );
      });
      samples.push(performance.now() - started);
    }

    act(() => root.unmount());
    container.remove();
    samples.sort((a, b) => a - b);
    const p95 = samples[Math.floor(samples.length * 0.95)] ?? Number.POSITIVE_INFINITY;
    const max = samples[samples.length - 1] ?? Number.POSITIVE_INFINITY;
    console.log({
      finalChars: finalMessage.length,
      updates: samples.length,
      p95Ms: Number(p95.toFixed(2)),
      maxMs: Number(max.toFixed(2)),
    });
    expect(p95).toBeLessThan(16.67);
  });

  it('keeps 50 KB mixed multi-block streaming (code + tables + prose) well within 60/120 Hz frame budget', () => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    const container = document.createElement('div');
    document.body.appendChild(container);
    const root = createRoot(container);

    const section = [
      '## Performance Section',
      '',
      'Incremental **prefix-freeze** keeps completed paragraphs frozen while only lexing the active tail.',
      '',
      '```typescript',
      'export function fastPath(x: number): number {',
      '  return x * 2 + 1;',
      '}',
      '```',
      '',
      '| Metric | Before | After |',
      '| --- | ---: | ---: |',
      '| Frame p95 | 18.4ms | +95% |',
      '',
    ].join('\n');
    const finalMessage = section.repeat(140); // ~50 KB, 560+ top-level blocks
    const samples: number[] = [];

    for (let end = 128; end <= finalMessage.length; end += 128) {
      const started = performance.now();
      act(() => {
        root.render(
          <MarkdownContent
            content={finalMessage.slice(0, end)}
            className="assistant-msg"
            isStreaming
          />,
        );
      });
      samples.push(performance.now() - started);
    }

    // Measure end-of-stream transition (must NOT remount completed blocks!).
    const endStarted = performance.now();
    act(() => {
      root.render(
        <MarkdownContent
          content={finalMessage}
          className="assistant-msg"
          isStreaming={false}
        />,
      );
    });
    const completionMs = performance.now() - endStarted;

    act(() => root.unmount());
    container.remove();
    samples.sort((a, b) => a - b);
    const p50 = samples[Math.floor(samples.length * 0.5)] ?? Number.POSITIVE_INFINITY;
    const p95 = samples[Math.floor(samples.length * 0.95)] ?? Number.POSITIVE_INFINITY;
    const max = samples[samples.length - 1] ?? Number.POSITIVE_INFINITY;
    console.log({
      scenario: '50KB mixed multi-block',
      finalChars: finalMessage.length,
      updates: samples.length,
      p50Ms: Number(p50.toFixed(2)),
      p95Ms: Number(p95.toFixed(2)),
      maxMs: Number(max.toFixed(2)),
      completionTransitionMs: Number(completionMs.toFixed(2)),
    });
    expect(p95).toBeLessThan(16.67);
    expect(completionMs).toBeLessThan(16.67);
  });
});
