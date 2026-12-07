import { useEffect, useMemo, useState, memo } from 'react';
import DOMPurify from 'dompurify';
import { Marked, type Links, type Token, type TokensList } from 'marked';
import { CodeBlock } from './CodeBlock';
import {
  extractMath,
  hasPotentialMathDelimiters,
  isKatexLoaded,
  restoreMath,
  subscribeKatexLoaded,
} from './markdownMath';

// ── Marked configuration ──────────────────────────────────────────────
const markedInstance = new Marked({
  gfm: true,
  breaks: true,
  async: false,
});

const MAX_ACTIVE_RICH_BLOCK_CHARS = 2_048;

// ── DOMPurify configuration ──────────────────────────────────────────
const PURIFY_CONFIG = {
  ALLOWED_TAGS: [
    'p', 'br', 'hr', 'strong', 'em', 'del', 's', 'code', 'pre', 'blockquote',
    'ul', 'ol', 'li', 'table', 'thead', 'tbody', 'tr', 'th', 'td',
    'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'a', 'img', 'span', 'div',
    'sup', 'sub', 'mark',
  ],
  ALLOWED_ATTR: ['href', 'src', 'alt', 'title', 'class', 'target', 'rel', 'colspan', 'rowspan'],
  ALLOW_DATA_ATTR: false,
  FORBID_TAGS: ['style', 'script', 'iframe', 'object', 'embed', 'form', 'input'],
  FORBID_ATTR: ['style', 'onerror', 'onload', 'onclick', 'onmouseover'],
};

// ── Bounded LRU cache for static markdown HTML (eliminates DOMPurify spikes on scroll re-mount) ──
const MAX_MARKDOWN_CACHE_ENTRIES = 250;
const markdownHtmlCache = new Map<string, { __html: string }>();

export function parseMarkdown(raw: string): { __html: string } {
  // Include KaTeX readiness in key only when math delimiters are present, so
  // non-math entries hit immediately and math entries refresh once KaTeX loads.
  const katexFlag = hasPotentialMathDelimiters(raw) ? (isKatexLoaded() ? '1' : '0') : 'n';
  const cacheKey = `${katexFlag}:${raw}`;
  const cached = markdownHtmlCache.get(cacheKey);
  if (cached) {
    markdownHtmlCache.delete(cacheKey);
    markdownHtmlCache.set(cacheKey, cached);
    return cached;
  }

  const { text, htmls } = extractMath(raw);
  const html = markedInstance.parse(text);
  const htmlStr = typeof html === 'string' ? html : '';
  const result = sanitizeMarkdownHtml(htmlStr, htmls);

  if (markdownHtmlCache.size >= MAX_MARKDOWN_CACHE_ENTRIES) {
    const oldest = markdownHtmlCache.keys().next().value;
    if (oldest !== undefined) markdownHtmlCache.delete(oldest);
  }
  markdownHtmlCache.set(cacheKey, result);
  return result;
}

function sanitizeMarkdownHtml(html: string, mathHtmls: string[] = []): { __html: string } {
  const sanitized = DOMPurify.sanitize(html, PURIFY_CONFIG);
  return { __html: enhanceMarkdownTables(restoreMath(sanitized, mathHtmls)) };
}

/** Wrap tables for scroll/frame, and softly tint signed % cells. */
function enhanceMarkdownTables(html: string): string {
  if (!html.includes('<table') && !html.includes('<td')) {
    return html;
  }
  let out = html
    .replace(/<table(\s[^>]*)?>/gi, '<div class="md-table-wrap"><table$1>')
    .replace(/<\/table>/gi, '</table></div>');

  out = out.replace(
    /<td([^>]*)>(\s*[+-]\d+(?:\.\d+)?%\s*)<\/td>/gi,
    (_match, attrs: string, content: string) => {
      const cls = content.trim().startsWith('-') ? 'md-cell-neg' : 'md-cell-pos';
      const nextAttrs = /class\s*=/i.test(attrs)
        ? attrs.replace(/class\s*=\s*(["'])/i, `class=$1${cls} `)
        : `${attrs} class="${cls}"`;
      return `<td${nextAttrs}>${content}</td>`;
    },
  );

  return out;
}

interface MarkdownContentProps {
  content: string;
  className?: string;
  plainText?: boolean;
  isStreaming?: boolean;
}

interface StreamingMarkdownBlock {
  type: string;
  raw: string;
  token: Token;
  active: boolean;
  definitionsSignature: string;
}

interface StreamingBlockProps {
  block: StreamingMarkdownBlock;
  links: Links;
  index: number;
  katexReady: boolean;
}

function formatLinkDefinitions(links: Links): string {
  return Object.entries(links)
    .map(([label, def]) => {
      if (!def?.href) return null;
      const title = def.title ? ` "${def.title.replace(/"/g, '\\"')}"` : '';
      return `[${label}]: ${def.href}${title}`;
    })
    .filter((line): line is string => Boolean(line))
    .join('\n');
}

function parseMarkdownToken(token: Token, links: Links): { __html: string } {
  const { text, htmls } = extractMath(token.raw);

  // No math: keep the original token so streaming memoization stays stable and
  // reference links already resolved on the full-document lex are preserved.
  if (htmls.length === 0) {
    const tokens = [token] as TokensList;
    tokens.links = links;
    const html = markedInstance.parser(tokens);
    return sanitizeMarkdownHtml(typeof html === 'string' ? html : '');
  }

  // Marked resolves reference links at lex time. Re-lex the math-substituted
  // fragment together with document-level definitions so [text][ref] still works.
  const defs = formatLinkDefinitions(links);
  const synthetic = defs ? `${text}\n\n${defs}` : text;
  const lexed = markedInstance.lexer(synthetic);
  const html = markedInstance.parser(lexed);
  return sanitizeMarkdownHtml(typeof html === 'string' ? html : '', htmls);
}

function StreamingPlainBlock({ text }: { text: string }) {
  return (
    <pre
      data-streaming-plain="true"
      style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}
    >
      {text}
    </pre>
  );
}

const StreamingBlock = memo(function StreamingBlock({
  block,
  links,
  index,
  katexReady: _katexReady,
}: StreamingBlockProps) {
  if (block.type === 'code') {
    const code = 'text' in block.token && typeof block.token.text === 'string'
      ? block.token.text
      : block.raw;
    const language = 'lang' in block.token && typeof block.token.lang === 'string'
      ? block.token.lang
      : 'plaintext';
    if (block.active) {
      return (
        <div data-streaming-block={index}>
          <StreamingPlainBlock text={code} />
        </div>
      );
    }
    return (
      <div data-streaming-block={index}>
        <CodeBlock code={code} language={language || 'plaintext'} />
      </div>
    );
  }

  if (block.active && block.raw.length > MAX_ACTIVE_RICH_BLOCK_CHARS) {
    return (
      <div data-streaming-block={index}>
        <StreamingPlainBlock text={block.raw} />
      </div>
    );
  }

  try {
    return (
      <div
        data-streaming-block={index}
        dangerouslySetInnerHTML={parseMarkdownToken(block.token, links)}
      />
    );
  } catch {
    return (
      <div data-streaming-block={index}>
        <StreamingPlainBlock text={block.raw} />
      </div>
    );
  }
}, (prev, next) => (
  prev.block.type === next.block.type
  && prev.block.raw === next.block.raw
  && prev.block.active === next.block.active
  && prev.block.definitionsSignature === next.block.definitionsSignature
  && prev.index === next.index
  && prev.katexReady === next.katexReady
));

function normalizeReferenceLabel(label: string): string {
  return label.trim().replace(/\s+/g, ' ').toLowerCase();
}

function referenceLabel(raw: string): string | null {
  const source = raw.startsWith('!') ? raw.slice(1) : raw;
  const full = source.match(/^\[([^\]]*)\]\[([^\]]*)\]$/);
  if (full) return normalizeReferenceLabel(full[2] || full[1]);
  const shortcut = source.match(/^\[([^\]]+)\]$/);
  return shortcut ? normalizeReferenceLabel(shortcut[1]) : null;
}

function referencedDefinitionsSignature(token: Token, links: Links): string {
  // Fast path: skip full AST walk + JSON serialization when the document defines no ref links.
  let hasAnyLink = false;
  for (const _ in links) {
    hasAnyLink = true;
    break;
  }
  if (!hasAnyLink) return '';

  const referenced = new Set<string>();
  markedInstance.walkTokens([token], (child) => {
    if (child.type !== 'link' && child.type !== 'image') return;
    const label = referenceLabel(child.raw);
    if (label && links[label]) referenced.add(label);
  });
  return JSON.stringify(
    [...referenced]
      .sort((a, b) => a.localeCompare(b))
      .map((key) => [key, links[key].href, links[key].title]),
  );
}

function StreamingMarkdownContent({ content, katexReady }: { content: string; katexReady: boolean }) {
  const parsed = useMemo(() => {
    try {
      const tokens = markedInstance.lexer(content);
      const visible = tokens.filter((token) => token.type !== 'space' && token.type !== 'def');
      const lastIndex = visible.length - 1;
      const blocks: StreamingMarkdownBlock[] = visible.map((token, index) => ({
        type: token.type,
        raw: token.raw,
        token,
        active: index === lastIndex,
        definitionsSignature: referencedDefinitionsSignature(token, tokens.links),
      }));
      return {
        blocks,
        links: tokens.links,
        failed: false,
      };
    } catch {
      return {
        blocks: [],
        links: {} as Links,
        failed: true,
      };
    }
  }, [content]);

  if (parsed.failed) {
    return <StreamingPlainBlock text={content} />;
  }

  return (
    <>
      {parsed.blocks.map((block, index) => (
        <StreamingBlock
          key={index}
          block={block}
          links={parsed.links}
          index={index}
          katexReady={katexReady}
        />
      ))}
    </>
  );
}

function StaticMarkdownContent({ content, katexReady }: { content: string; katexReady: boolean }) {
  // Parse markdown and extract code blocks (memoizing HTML per text segment).
  const segments = useMemo(() => {
    const segments: Array<
      | { type: 'text'; html: { __html: string } }
      | { type: 'code'; content: string; language?: string }
    > = [];
    const codeBlockRegex = /```(\w*)\n([\s\S]*?)```/g;
    let lastIndex = 0;
    let match;

    while ((match = codeBlockRegex.exec(content)) !== null) {
      if (match.index > lastIndex) {
        const textContent = content.substring(lastIndex, match.index);
        if (textContent.trim()) {
          segments.push({ type: 'text', html: parseMarkdown(textContent) });
        }
      }

      segments.push({
        type: 'code',
        content: match[2],
        language: match[1] || 'plaintext',
      });

      lastIndex = match.index + match[0].length;
    }

    if (lastIndex < content.length) {
      const remaining = content.substring(lastIndex);
      const unclosedMatch = remaining.match(/```(\w*)\n([\s\S]*)$/);
      if (unclosedMatch) {
        const textBefore = remaining.substring(0, unclosedMatch.index);
        if (textBefore.trim()) {
          segments.push({ type: 'text', html: parseMarkdown(textBefore) });
        }
        segments.push({
          type: 'code',
          content: unclosedMatch[2],
          language: unclosedMatch[1] || 'plaintext',
        });
      } else if (remaining.trim()) {
        segments.push({ type: 'text', html: parseMarkdown(remaining) });
      }
    }

    return segments;
  }, [content, katexReady]);

  return (
    <>
      {segments.map((segment, idx) => {
        if (segment.type === 'code') {
          return (
            <CodeBlock
              key={`code-${idx}`}
              code={segment.content}
              language={segment.language || 'plaintext'}
            />
          );
        }
        return <div key={`text-${idx}`} dangerouslySetInnerHTML={segment.html} />;
      })}
    </>
  );
}

/**
 * Markdown renderer with custom code block rendering.
 *
 * Pass `plainText` to render content as preformatted text without any markdown
 * parsing (e.g. tool output that may contain markdown special chars like #).
 * While `isStreaming`, completed top-level blocks stay memoized and only the
 * active tail is reparsed.
 */
export const MarkdownContent = memo(function MarkdownContent({
  content,
  className,
  plainText = false,
  isStreaming = false,
}: MarkdownContentProps) {
  const trimmedContent = useMemo(() => content.trimEnd(), [content]);
  const maybeHasMath = !plainText && hasPotentialMathDelimiters(trimmedContent);
  const [katexReady, setKatexReady] = useState(() => isKatexLoaded());

  useEffect(() => {
    if (!maybeHasMath || katexReady) return;
    if (isKatexLoaded()) {
      setKatexReady(true);
      return;
    }
    return subscribeKatexLoaded(() => setKatexReady(true));
  }, [maybeHasMath, katexReady]);

  const handleClick = (e: React.MouseEvent) => {
    const target = e.target as HTMLElement;
    const a = target.closest('a');
    if (a && a.href) {
      e.preventDefault();
      import('@tauri-apps/plugin-opener')
        .then(({ openUrl }) => openUrl(a.href))
        .catch(console.error);
    }
  };

  if (plainText) {
    return (
      <div
        className={className}
        style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}
        onClick={handleClick}
      >
        {trimmedContent}
      </div>
    );
  }

  return (
    <div className={className} onClick={handleClick}>
      {isStreaming
        ? <StreamingMarkdownContent content={trimmedContent} katexReady={katexReady} />
        : <StaticMarkdownContent content={trimmedContent} katexReady={katexReady} />}
    </div>
  );
});
