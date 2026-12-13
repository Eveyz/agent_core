import { memo, useMemo } from 'react';
import { useLiveStreamText } from '../../features/chat/liveStreamStore';

const ThinkingParagraph = memo(function ThinkingParagraph({ text }: { text: string }) {
  return <div className="thinking-paragraph">{text}</div>;
});

/**
 * Leaf thinking-trace renderer:
 * 1. Subscribes directly to `liveStreamStore` so high-frequency thinking deltas
 *    never re-render `TurnIterationUI`, `AgentTurnUI`, or parent containers.
 * 2. Splits reasoning text on paragraph breaks (`\n\n`) so completed paragraphs
 *    stay frozen in the DOM and WKWebView only re-shapes/re-layouts the active
 *    tail paragraph instead of all 20-30 KB on every frame.
 */
export const ThinkingBlock = memo(function ThinkingBlock({
  baseText,
  streamKey,
  isStreaming,
}: {
  baseText: string;
  streamKey: string | null;
  isStreaming: boolean;
}) {
  const liveTail = useLiveStreamText(isStreaming ? streamKey : null);
  const fullText = liveTail ? baseText + liveTail : baseText;

  const paragraphs = useMemo(() => {
    if (!fullText) return [];
    // Fast path for short traces (< 2 KB) without paragraph breaks.
    if (fullText.length < 2_048 && !fullText.includes('\n\n')) {
      return [fullText];
    }
    return fullText.split(/\n{2,}/);
  }, [fullText]);

  if (paragraphs.length === 0 && !isStreaming) return null;

  const lastIndex = paragraphs.length - 1;
  return (
    <div className="thinking-block">
      {paragraphs.map((para, idx) =>
        idx < lastIndex ? (
          <ThinkingParagraph key={idx} text={para} />
        ) : (
          <div key={idx} className="thinking-paragraph">
            {para}
            {isStreaming ? <span className="typing-dot typing-dot-style">...</span> : null}
          </div>
        ),
      )}
      {paragraphs.length === 0 && isStreaming ? (
        <span className="typing-dot typing-dot-style">...</span>
      ) : null}
    </div>
  );
});
