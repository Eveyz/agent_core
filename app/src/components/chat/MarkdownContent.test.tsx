// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MarkdownContent } from './MarkdownContent';
import { ensureKatexLoaded } from './markdownMath';

beforeAll(async () => {
  await ensureKatexLoaded();
});

describe('MarkdownContent streaming rendering', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(() => {
    act(() => root.unmount());
    container.remove();
  });

  function render(content: string, isStreaming = true) {
    act(() => {
      root.render(
        <MarkdownContent
          content={content}
          className="assistant-msg"
          isStreaming={isStreaming}
        />,
      );
    });
  }

  it('keeps completed blocks mounted while only the active tail grows', () => {
    render('First **complete** paragraph.\n\nActive tail');
    const message = container.querySelector('.assistant-msg');
    expect(message?.children).toHaveLength(2);
    const completedBlock = message?.children[0];
    expect(completedBlock?.querySelector('strong')?.textContent).toBe('complete');

    render('First **complete** paragraph.\n\nActive tail keeps growing');

    const updatedMessage = container.querySelector('.assistant-msg');
    expect(updatedMessage?.children[0]).toBe(completedBlock);
    expect(updatedMessage?.children[1]?.textContent).toContain('keeps growing');
  });

  it('preserves multi-line GFM structures as one rendered block', () => {
    render('- first\n\n- second\n\nTail');
    const message = container.querySelector('.assistant-msg');
    expect(message?.querySelectorAll('ul')).toHaveLength(1);
    expect(message?.querySelectorAll('li')).toHaveLength(2);
    expect(message?.children).toHaveLength(2);
  });

  it('renders headings, blockquotes, and GFM tables while streaming', () => {
    render([
      'Heading',
      '-------',
      '',
      '> quoted text',
      '',
      '| Name | Value |',
      '| --- | ---: |',
      '| Alpha | +12% |',
      '',
      'Tail',
    ].join('\n'));

    expect(container.querySelector('h2')?.textContent).toBe('Heading');
    expect(container.querySelector('blockquote')?.textContent).toContain('quoted text');
    expect(container.querySelector('table')).not.toBeNull();
    expect(container.querySelector('td.md-cell-pos')?.textContent).toContain('+12%');
  });

  it('promotes incomplete inline markup when its closing delimiter arrives', () => {
    render('**partial');
    expect(container.querySelector('strong')).toBeNull();

    render('**partial**');

    expect(container.querySelector('strong')?.textContent).toBe('partial');
  });

  it('resolves reference links using document-level definitions', () => {
    render('[OpenAI][site]\n\n[site]: https://openai.com\n\nTail');
    expect(container.querySelector('a')?.getAttribute('href')).toBe('https://openai.com');
  });

  it('invalidates only blocks affected by a changed reference definition', () => {
    render('No reference here.\n\n[OpenAI][site]\n\n[site]: https://one.example\n\nTail');
    const initialParagraphs = container.querySelectorAll('p');
    const unrelatedParagraph = initialParagraphs[0];
    const referencedParagraph = initialParagraphs[1];

    render('No reference here.\n\n[OpenAI][site]\n\n[site]: https://two.example\n\nTail');

    const updatedParagraphs = container.querySelectorAll('p');
    expect(updatedParagraphs[0]).toBe(unrelatedParagraph);
    expect(updatedParagraphs[1]).not.toBe(referencedParagraph);
    expect(updatedParagraphs[1].querySelector('a')?.getAttribute('href')).toBe('https://two.example');
  });

  it('renders an active incomplete code fence without starting CodeBlock highlighting', () => {
    render('```rust\nfn main() {');
    expect(container.querySelector('.code-block-wrapper')).toBeNull();
    expect(container.querySelector('pre')?.textContent).toContain('fn main() {');
  });

  it('waits for a following block before highlighting a closed streaming fence', () => {
    const code = '```rust\nfn main() {}\n```';
    render(code);
    expect(container.querySelector('.code-block-wrapper')).toBeNull();

    render(`${code}\n\nTail`);

    expect(container.querySelector('.code-block-wrapper')).not.toBeNull();
  });

  it('falls back to bounded plain text for a very long active block', () => {
    const content = `**${'x'.repeat(2_100)}`;
    render(content);
    expect(container.querySelector('[data-streaming-plain="true"]')?.textContent).toBe(content);
    expect(container.querySelector('strong')).toBeNull();
  });

  it('uses the canonical full-document renderer after streaming completes', () => {
    render('**finished**', false);
    expect(container.querySelector('strong')?.textContent).toBe('finished');
    expect(container.querySelector('[data-streaming-block]')).toBeNull();
  });

  it('sanitizes raw HTML in streaming blocks', () => {
    render('<img src="x" onerror="alert(1)">\n\n[unsafe](javascript:alert(1))\n\nTail');
    const image = container.querySelector('img');
    expect(image).not.toBeNull();
    expect(image?.hasAttribute('onerror')).toBe(false);
    expect(container.querySelector('a')?.hasAttribute('href')).toBe(false);
  });

  it('renders inline and display KaTeX while streaming', () => {
    render('Mean $\\mu$ stays.\n\n$$\\sigma^2$$\n\nTail');
    expect(container.querySelector('.katex')).not.toBeNull();
    expect(container.querySelector('.md-math-display')).not.toBeNull();
    expect(container.textContent).toContain('μ');
  });

  it('keeps reference links working in blocks that also contain math', () => {
    render('See [docs][site] for $\\alpha$.\n\n[site]: https://example.com\n\nTail');
    expect(container.querySelector('a')?.getAttribute('href')).toBe('https://example.com');
    expect(container.querySelector('.katex')).not.toBeNull();
  });

  it('keeps completed blocks and CodeBlocks mounted without remount cliff when streaming finishes', () => {
    const content = [
      'Intro paragraph with **bold**.',
      '',
      '```rust',
      'fn main() { println!("hi"); }',
      '```',
      '',
      'Final tail paragraph.',
    ].join('\n');

    render(content, true);
    const message = container.querySelector('.assistant-msg');
    expect(message?.children).toHaveLength(3);
    const introNode = message?.children[0];
    const codeWrapperNode = message?.querySelector('.code-block-wrapper');
    expect(codeWrapperNode).not.toBeNull();

    // Streaming ends -> exact same completed DOM nodes & CodeBlock stay mounted!
    render(content, false);
    const finishedMessage = container.querySelector('.assistant-msg');
    expect(finishedMessage?.children[0]).toBe(introNode);
    expect(finishedMessage?.querySelector('.code-block-wrapper')).toBe(codeWrapperNode);
    expect(container.querySelector('[data-streaming-block]')).toBeNull();
  });

  it('freezes earlier blocks incrementally across long multi-paragraph streams and still resolves late link defs', () => {
    const blocks = Array.from({ length: 12 }, (_, i) => `Paragraph ${i} with **emphasis** and [ref][link].`);
    let acc = '';
    for (let i = 0; i < blocks.length; i++) {
      acc += (i > 0 ? '\n\n' : '') + blocks[i];
      render(acc, true);
    }
    const firstNode = container.querySelector('.assistant-msg')?.children[0];
    render(`${acc}\n\nMore tail text`, true);
    expect(container.querySelector('.assistant-msg')?.children[0]).toBe(firstNode);

    // A late link definition arrives at the bottom -> prefix invalidates cleanly and links resolve!
    render(`${acc}\n\n[link]: https://late.example\n\nTail`, true);
    expect(container.querySelector('a')?.getAttribute('href')).toBe('https://late.example');
  });

  it('adds gentle reveal class only to blocks born while streaming, not static history', () => {
    render('Static historical paragraph.', false);
    expect(container.querySelector('.md-block-reveal')).toBeNull();

    render('First paragraph.\n\nSecond streaming paragraph.', true);
    const children = container.querySelector('.assistant-msg')?.children;
    expect(children?.[1]?.classList.contains('md-block-reveal')).toBe(true);
  });

  it('marks plaintext/terminal fenced blocks with data-terminal and toggles line wrapping', () => {
    render('```\n=== A* (Manhattan h) ===\n... .#. #*\n### .#.##.*\n```', false);
    const wrapper = container.querySelector('.code-block-wrapper');
    expect(wrapper?.getAttribute('data-terminal')).toBe('true');
    expect(wrapper?.querySelector('.code-block-language')?.textContent).toBe('Plain Text');

    const contentEl = wrapper?.querySelector('.code-block-content');
    expect(contentEl?.classList.contains('is-wrapping')).toBe(false);

    const wrapBtn = wrapper?.querySelector<HTMLButtonElement>('button[aria-label="Wrap lines"]');
    expect(wrapBtn).not.toBeNull();
    act(() => {
      wrapBtn!.click();
    });
    expect(contentEl?.classList.contains('is-wrapping')).toBe(true);
    expect(wrapBtn!.getAttribute('aria-pressed')).toBe('true');
  });
});
