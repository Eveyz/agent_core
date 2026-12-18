import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, memo } from 'react';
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
import { ByteLruCache, hashCacheKey, utf16Bytes } from '../../utils/byteLruCache';
import { openExternalUrl } from '../../utils/openExternalUrl';
import { registerMemoryTrimmer } from '../../utils/memoryPressure';

// ── Marked configuration ──────────────────────────────────────────────
const markedInstance = new Marked({
  gfm: true,
  breaks: true,
  async: false,
});

const MAX_ACTIVE_RICH_BLOCK_CHARS = 2_048;
/** Detects Markdown link reference definitions (`[label]: https://...`) in a tail chunk. */
const LINK_DEF_LINE_RE = /^[ \t]{0,3}\[[^\]\n]+\]:[ \t]/m;
/** Detects block-level structural markers inside an oversized unbroken streaming tail. */
const BLOCK_STRUCTURE_RE = /(?:^|\n)[ \t]{0,3}(?:```|~~~|#{1,6}[ \t]|>[ \t]?|[-*+][ \t]|\d+\.[ \t]|\||---+|===+|\*\*\*+)/;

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

// ── Strictly byte-budgeted LRU cache for sanitized markdown HTML (6 MB max) ──
const MARKDOWN_CACHE_MAX_BYTES = 6 * 1024 * 1024;
const MARKDOWN_CACHE_MAX_ENTRIES = 400;
const markdownHtmlCache = new ByteLruCache<{ __html: string }>({
  maxBytes: MARKDOWN_CACHE_MAX_BYTES,
  maxEntries: MARKDOWN_CACHE_MAX_ENTRIES,
  sizeOf: (entry) => utf16Bytes(entry.__html),
});

registerMemoryTrimmer((ratio) => markdownHtmlCache.trimToRatio(ratio));

function markdownCacheKey(raw: string): string {
  // Include KaTeX readiness in key only when math delimiters are present, so
  // non-math entries hit immediately and math entries refresh once KaTeX loads.
  const katexFlag = hasPotentialMathDelimiters(raw) ? (isKatexLoaded() ? '1' : '0') : 'n';
  return hashCacheKey(katexFlag, raw);
}

export function parseMarkdown(raw: string): { __html: string } {
  const cacheKey = markdownCacheKey(raw);
  const cached = markdownHtmlCache.get(cacheKey);
  if (cached) return cached;

  const { text, htmls } = extractMath(raw);
  const html = markedInstance.parse(text);
  const htmlStr = typeof html === 'string' ? html : '';
  const result = sanitizeMarkdownHtml(htmlStr, htmls);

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

interface MarkdownBlock {
  type: string;
  raw: string;
  token: Token;
  active: boolean;
  definitionsSignature: string;
}

interface MarkdownBlockProps {
  block: MarkdownBlock;
  links: Links;
  index: number;
  katexReady: boolean;
}

function hasAnyKeys(obj: Links): boolean {
  for (const _ in obj) return true;
  return false;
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

function parseMarkdownToken(
  token: Token,
  links: Links,
  allowCache: boolean,
): { __html: string } {
  // Reuse byte-budgeted LRU cache for finalized blocks with no document-level link refs.
  const canCache = allowCache && !hasAnyKeys(links);
  const cacheKey = canCache ? markdownCacheKey(token.raw) : null;
  if (cacheKey) {
    const cached = markdownHtmlCache.get(cacheKey);
    if (cached) return cached;
  }

  const { text, htmls } = extractMath(token.raw);

  // No math: keep the original token so streaming memoization stays stable and
  // reference links already resolved on the full-document lex are preserved.
  let result: { __html: string };
  if (htmls.length === 0) {
    const tokens = [token] as TokensList;
    tokens.links = links;
    const html = markedInstance.parser(tokens);
    result = sanitizeMarkdownHtml(typeof html === 'string' ? html : '');
  } else {
    // Marked resolves reference links at lex time. Re-lex the math-substituted
    // fragment together with document-level definitions so [text][ref] still works.
    const defs = formatLinkDefinitions(links);
    const synthetic = defs ? `${text}\n\n${defs}` : text;
    const lexed = markedInstance.lexer(synthetic);
    const html = markedInstance.parser(lexed);
    result = sanitizeMarkdownHtml(typeof html === 'string' ? html : '', htmls);
  }

  if (cacheKey) {
    markdownHtmlCache.set(cacheKey, result);
  }
  return result;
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

const MarkdownBlockView = memo(function MarkdownBlockView({
  block,
  links,
  index,
  katexReady: _katexReady,
}: MarkdownBlockProps) {
  const streamingAttr = block.active ? index : undefined;
  // Animate gentle fade/glide ONLY for blocks first born during active streaming
  // (never when mounting static history or remounting during scroll).
  const revealClass = useRef(block.active ? 'md-block-reveal' : undefined).current;

  if (block.type === 'code') {
    const code = 'text' in block.token && typeof block.token.text === 'string'
      ? block.token.text
      : block.raw;
    const language = 'lang' in block.token && typeof block.token.lang === 'string'
      ? block.token.lang
      : 'plaintext';
    if (block.active) {
      return (
        <div className={revealClass} data-streaming-block={streamingAttr}>
          <StreamingPlainBlock text={code} />
        </div>
      );
    }
    return (
      <div className={revealClass} data-streaming-block={streamingAttr}>
        <CodeBlock code={code} language={language || 'plaintext'} />
      </div>
    );
  }

  if (block.active && block.raw.length > MAX_ACTIVE_RICH_BLOCK_CHARS) {
    return (
      <div className={revealClass} data-streaming-block={streamingAttr}>
        <StreamingPlainBlock text={block.raw} />
      </div>
    );
  }

  try {
    return (
      <div
        className={revealClass}
        data-streaming-block={streamingAttr}
        dangerouslySetInnerHTML={parseMarkdownToken(block.token, links, !block.active)}
      />
    );
  } catch {
    return (
      <div className={revealClass} data-streaming-block={streamingAttr}>
        <StreamingPlainBlock text={block.raw} />
      </div>
    );
  }
}, (prev, next) => (
  prev.index === next.index
  && prev.katexReady === next.katexReady
  && (
    prev.block === next.block
    || (
      prev.block.type === next.block.type
      && prev.block.raw === next.block.raw
      && prev.block.active === next.block.active
      && prev.block.definitionsSignature === next.block.definitionsSignature
    )
  )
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
  if (!hasAnyKeys(links)) return '';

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

const BLOCK_CHUNK_SIZE = 16;

interface BlockChunkProps {
  blocks: MarkdownBlock[];
  startIndex: number;
  links: Links;
  katexReady: boolean;
}

/**
 * Memoized Fragment chunk of up to 16 top-level blocks.
 *
 * Returning a Fragment keeps `.assistant-msg` DOM children completely flat while
 * allowing React to skip reconciling all frozen chunks (`prev.blocks === next.blocks`)
 * in O(1) instead of creating & diffing hundreds of block elements every frame.
 */
const MarkdownBlockChunk = memo(function MarkdownBlockChunk({
  blocks,
  startIndex,
  links,
  katexReady,
}: BlockChunkProps) {
  return (
    <>
      {blocks.map((block, offset) => {
        const index = startIndex + offset;
        return (
          <MarkdownBlockView
            key={index}
            block={block}
            links={links}
            index={index}
            katexReady={katexReady}
          />
        );
      })}
    </>
  );
}, (prev, next) => (
  prev.blocks === next.blocks
  && prev.startIndex === next.startIndex
  && prev.katexReady === next.katexReady
  && prev.links === next.links
));

interface CommittedPrefixState {
  source: string;
  offset: number;
  /** Full frozen chunks of exact length BLOCK_CHUNK_SIZE — stable array refs forever! */
  fullChunks: MarkdownBlock[][];
  /** Partial committed tail (< BLOCK_CHUNK_SIZE) waiting to fill the next chunk. */
  partialCommitted: MarkdownBlock[];
  hasLinkDefs: boolean;
}

const EMPTY_LINKS: Links = {};

function createEmptyPrefixState(): CommittedPrefixState {
  return { source: '', offset: 0, fullChunks: [], partialCommitted: [], hasLinkDefs: false };
}

function appendToChunks(
  prevFullChunks: MarkdownBlock[][],
  prevPartial: MarkdownBlock[],
  added: MarkdownBlock[],
): { fullChunks: MarkdownBlock[][]; partialCommitted: MarkdownBlock[] } {
  if (added.length === 0) {
    return { fullChunks: prevFullChunks, partialCommitted: prevPartial };
  }
  const fullChunks = prevFullChunks.slice();
  let current = prevPartial.length > 0 ? prevPartial.slice() : [];
  for (let i = 0; i < added.length; i++) {
    current.push(added[i]);
    if (current.length === BLOCK_CHUNK_SIZE) {
      fullChunks.push(current);
      current = [];
    }
  }
  return { fullChunks, partialCommitted: current };
}

function buildRenderChunks(
  fullChunks: MarkdownBlock[][],
  partialCommitted: MarkdownBlock[],
  tailBlocks: MarkdownBlock[],
): MarkdownBlock[][] {
  if (partialCommitted.length === 0 && tailBlocks.length === 0) {
    return fullChunks;
  }
  const chunks = fullChunks.slice();
  let current = partialCommitted.length > 0 ? partialCommitted.slice() : [];
  for (let i = 0; i < tailBlocks.length; i++) {
    current.push(tailBlocks[i]);
    if (current.length === BLOCK_CHUNK_SIZE) {
      chunks.push(current);
      current = [];
    }
  }
  if (current.length > 0) {
    chunks.push(current);
  }
  return chunks;
}

/**
 * Unified incremental block renderer used for BOTH streaming and completed states.
 *
 * Key optimizations:
 * 1. Incremental prefix-freeze: completed top-level blocks separated from the
 *    active tail by a non-list block are frozen into immutable 16-block chunks.
 *    Streaming a 50-100 KB document lexes ONLY the last 1-2 blocks (O(1)) and
 *    skips reconciling all frozen chunks in React via `MarkdownBlockChunk` memo.
 * 2. Zero end-of-stream remount cliff: when `isStreaming` flips `true -> false`,
 *    all previously committed blocks and `<CodeBlock>` instances remain mounted
 *    with identical keys and DOM nodes; only the final tail block flips to
 *    `active: false`.
 */
function BlockMarkdownContent({
  content,
  isStreaming,
  katexReady,
}: {
  content: string;
  isStreaming: boolean;
  katexReady: boolean;
}) {
  const prefixRef = useRef<CommittedPrefixState>(createEmptyPrefixState());

  const parsed = useMemo(() => {
    try {
      const prev = prefixRef.current;
      const canReusePrefix =
        prev.offset > 0
        && !prev.hasLinkDefs
        && content.length >= prev.offset
        && content.startsWith(prev.source);

      let baseOffset = 0;
      let fullChunks: MarkdownBlock[][] = [];
      let partialCommitted: MarkdownBlock[] = [];
      let tail = content;

      if (canReusePrefix) {
        const candidateTail = content.slice(prev.offset);
        // If a newly arrived chunk introduces a link reference definition `[ref]: url`,
        // fall back once to full-document lex so earlier blocks resolve the ref.
        if (!LINK_DEF_LINE_RE.test(candidateTail)) {
          baseOffset = prev.offset;
          fullChunks = prev.fullChunks;
          partialCommitted = prev.partialCommitted;
          tail = candidateTail;
        }
      }

      // Fast path: if streaming a single oversized unbroken paragraph OR unclosed
      // fenced code block (>2048 chars), it renders as `StreamingPlainBlock` anyway —
      // skip O(N) `marked.lexer(tail)` on every frame!
      const isUnclosedOversizedFence =
        isStreaming
        && tail.length > MAX_ACTIVE_RICH_BLOCK_CHARS
        && /^(?:```|~~~)/.test(tail)
        && !/\n(?:```|~~~)[ \t]*(?:\n|$)/.test(tail.slice(3));

      if (
        isUnclosedOversizedFence
        || (
          isStreaming
          && tail.length > MAX_ACTIVE_RICH_BLOCK_CHARS
          && !tail.includes('\n\n')
          && !BLOCK_STRUCTURE_RE.test(tail)
          && !LINK_DEF_LINE_RE.test(tail)
        )
      ) {
        const syntheticBlock: MarkdownBlock = {
          type: 'paragraph',
          raw: tail,
          token: { type: 'paragraph', raw: tail, text: tail, tokens: [] } as Token,
          active: true,
          definitionsSignature: '',
        };
        return {
          chunks: buildRenderChunks(fullChunks, partialCommitted, [syntheticBlock]),
          links: EMPTY_LINKS,
          failed: false,
          nextPrefix: null as CommittedPrefixState | null,
        };
      }

      const rawTokens = markedInstance.lexer(tail);
      const links = rawTokens.links;
      const hasLinks = hasAnyKeys(links);

      // Find visible token indices in `rawTokens` so we can freeze closed prefix blocks.
      const visibleRawIndices: number[] = [];
      for (let i = 0; i < rawTokens.length; i++) {
        const t = rawTokens[i];
        if (t.type !== 'space' && t.type !== 'def') {
          visibleRawIndices.push(i);
        }
      }

      // Freeze every token strictly before the last non-list separator block
      // (leaving at least the last 2 visible blocks unfrozen so loose lists and
      // setext headings always parse identically to full-document Marked).
      let freezeRawEnd = 0;
      if (isStreaming && !hasLinks && visibleRawIndices.length >= 3) {
        let separatorRawIdx = -1;
        for (let v = visibleRawIndices.length - 2; v >= 1; v--) {
          const rawIdx = visibleRawIndices[v];
          if (rawTokens[rawIdx].type !== 'list') {
            separatorRawIdx = rawIdx;
            break;
          }
        }
        if (separatorRawIdx > 0) {
          freezeRawEnd = separatorRawIdx;
        }
      }

      // Compute exact character advance for the newly frozen slice, verifying verbatim
      // offset alignment against `tail` so `committedOffset` can never drift.
      let nextFullChunks = fullChunks;
      let nextPartial = partialCommitted;
      let nextOffset = baseOffset;
      let nextPrefix: CommittedPrefixState | null = null;
      if (freezeRawEnd > 0) {
        let relPos = 0;
        let alignedEnd = 0;
        for (let i = 0; i < freezeRawEnd; i++) {
          const rawStr = rawTokens[i].raw;
          if (!tail.startsWith(rawStr, relPos)) {
            break;
          }
          relPos += rawStr.length;
          alignedEnd = i + 1;
        }
        if (alignedEnd > 0 && relPos > 0) {
          const newlyFrozen: MarkdownBlock[] = [];
          for (let i = 0; i < alignedEnd; i++) {
            const tok = rawTokens[i];
            if (tok.type === 'space' || tok.type === 'def') continue;
            newlyFrozen.push({
              type: tok.type,
              raw: tok.raw,
              token: tok,
              active: false,
              definitionsSignature: '',
            });
          }
          if (newlyFrozen.length > 0) {
            const updated = appendToChunks(fullChunks, partialCommitted, newlyFrozen);
            nextFullChunks = updated.fullChunks;
            nextPartial = updated.partialCommitted;
            nextOffset = baseOffset + relPos;
            nextPrefix = {
              source: content.slice(0, nextOffset),
              offset: nextOffset,
              fullChunks: nextFullChunks,
              partialCommitted: nextPartial,
              hasLinkDefs: false,
            };
          }
          freezeRawEnd = alignedEnd;
        } else {
          freezeRawEnd = 0;
        }
      } else if (baseOffset === 0) {
        nextPrefix = {
          source: '',
          offset: 0,
          fullChunks: [],
          partialCommitted: [],
          hasLinkDefs: hasLinks,
        };
      }

      // Build tail blocks (typically only 1-2 blocks during steady-state streaming!).
      const tailVisible: Token[] = [];
      for (let i = freezeRawEnd; i < rawTokens.length; i++) {
        const tok = rawTokens[i];
        if (tok.type !== 'space' && tok.type !== 'def') {
          tailVisible.push(tok);
        }
      }

      const tailLastIdx = tailVisible.length - 1;
      const tailBlocks: MarkdownBlock[] = tailVisible.map((token, idx) => ({
        type: token.type,
        raw: token.raw,
        token,
        active: isStreaming && idx === tailLastIdx,
        definitionsSignature: hasLinks ? referencedDefinitionsSignature(token, links) : '',
      }));

      return {
        chunks: buildRenderChunks(nextFullChunks, nextPartial, tailBlocks),
        links: hasLinks ? links : EMPTY_LINKS,
        failed: false,
        nextPrefix,
      };
    } catch {
      return {
        chunks: [] as MarkdownBlock[][],
        links: EMPTY_LINKS,
        failed: true,
        nextPrefix: createEmptyPrefixState(),
      };
    }
  }, [content, isStreaming]);

  useLayoutEffect(() => {
    if (parsed.nextPrefix) {
      prefixRef.current = parsed.nextPrefix;
    }
  }, [parsed.nextPrefix]);

  if (parsed.failed) {
    return <StreamingPlainBlock text={content} />;
  }

  return (
    <>
      {parsed.chunks.map((chunk, chunkIdx) => (
        <MarkdownBlockChunk
          key={chunkIdx}
          blocks={chunk}
          startIndex={chunkIdx * BLOCK_CHUNK_SIZE}
          links={parsed.links}
          katexReady={katexReady}
        />
      ))}
    </>
  );
}

/**
 * Markdown renderer with custom code block rendering.
 *
 * Pass `plainText` to render content as preformatted text without any markdown
 * parsing (e.g. tool output that may contain markdown special chars like #).
 * Uses an O(1) incremental prefix-freeze block parser while streaming and keeps
 * completed blocks & `<CodeBlock>` instances mounted seamlessly on completion.
 */
export const MarkdownContent = memo(function MarkdownContent({
  content,
  className,
  plainText = false,
  isStreaming = false,
}: MarkdownContentProps) {
  const normalizedContent = useMemo(() => {
    const trimmed = content.trimEnd();
    return trimmed.includes('\r') ? trimmed.replace(/\r\n?/g, '\n') : trimmed;
  }, [content]);
  const [katexReady, setKatexReady] = useState(() => isKatexLoaded());
  const maybeHasMath = !plainText && !katexReady && hasPotentialMathDelimiters(normalizedContent);

  useEffect(() => {
    if (!maybeHasMath || katexReady) return;
    if (isKatexLoaded()) {
      setKatexReady(true);
      return;
    }
    return subscribeKatexLoaded(() => setKatexReady(true));
  }, [maybeHasMath, katexReady]);

  const handleClick = useCallback((e: React.MouseEvent) => {
    const target = e.target as HTMLElement;
    const a = target.closest('a');
    if (a && a.href) {
      e.preventDefault();
      void openExternalUrl(a.href);
    }
  }, []);

  if (plainText) {
    return (
      <div
        className={className}
        style={{ whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}
        onClick={handleClick}
      >
        {normalizedContent}
      </div>
    );
  }

  return (
    <div className={className} onClick={handleClick}>
      <BlockMarkdownContent
        content={normalizedContent}
        isStreaming={isStreaming}
        katexReady={katexReady}
      />
    </div>
  );
});
