import { memo, useEffect, useMemo, useState } from 'react';
import type { DiffRow } from '../chat/turnHelpers';

interface DiffGapRow {
  type: 'gap';
  gapSize: number;
  gapStartOld: number;
  gapStartNew: number;
}

type DiffDisplayItem = DiffRow | DiffGapRow;

/** Single-pass O(N) gap builder (tracks running old/new line cursors). */
function buildDiffItems(rows: DiffRow[], totalFileLines: number | null): DiffDisplayItem[] {
  if (rows.length === 0) return [];

  const res: DiffDisplayItem[] = [];
  let firstNewLine = 1;
  for (let i = 0; i < rows.length; i++) {
    const r = rows[i];
    if (r.newLineNo !== null) firstNewLine = r.newLineNo;
    if (r.oldLineNo !== null || r.newLineNo !== null) break;
  }

  if (firstNewLine > 1) {
    res.push({
      type: 'gap',
      gapSize: firstNewLine - 1,
      gapStartOld: 1,
      gapStartNew: 1,
    });
  }

  let prevNewLine = 0;
  let prevOldLine = 0;

  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    const newLine = row.newLineNo;

    if (i > 0 && newLine !== null && prevNewLine !== 0 && newLine > prevNewLine + 1) {
      res.push({
        type: 'gap',
        gapSize: newLine - prevNewLine - 1,
        gapStartOld: prevOldLine + 1,
        gapStartNew: prevNewLine + 1,
      });
    }

    res.push(row);

    if (row.newLineNo !== null) prevNewLine = row.newLineNo;
    if (row.oldLineNo !== null) prevOldLine = row.oldLineNo;
  }

  if (totalFileLines !== null && prevNewLine !== 0 && totalFileLines > prevNewLine) {
    res.push({
      type: 'gap',
      gapSize: totalFileLines - prevNewLine,
      gapStartOld: prevOldLine + 1,
      gapStartNew: prevNewLine + 1,
    });
  }

  return res;
}

interface FileDiffViewerProps {
  filePath: string;
  diffRows: DiffRow[];
  fileContent?: string;
  onFetchContent: (path: string) => void;
}

export const FileDiffViewer = memo(function FileDiffViewer({
  filePath,
  diffRows,
  fileContent,
  onFetchContent,
}: FileDiffViewerProps) {
  const fileLines = useMemo(
    () => (fileContent !== undefined ? fileContent.split('\n') : null),
    [fileContent],
  );

  const [items, setItems] = useState<DiffDisplayItem[]>([]);

  useEffect(() => {
    let activeRows = diffRows;
    if (diffRows.length === 0 && fileLines) {
      activeRows = fileLines.map((line, idx) => ({
        oldLineNo: null,
        newLineNo: idx + 1,
        oldText: '',
        newText: line,
        type: 'add' as const,
      }));
    }
    setItems(buildDiffItems(activeRows, fileLines ? fileLines.length : null));
  }, [diffRows, fileLines]);

  useEffect(() => {
    if (fileContent === undefined) {
      onFetchContent(filePath);
    }
  }, [fileContent, filePath, onFetchContent]);

  const expandGap = (gapIndex: number, direction: 'top' | 'bottom' | 'all') => {
    if (!fileLines) return;

    setItems((prev) => {
      const gap = prev[gapIndex];
      if (!gap || gap.type !== 'gap') return prev;
      const next = [...prev];

      const { gapSize, gapStartOld, gapStartNew } = gap;
      let linesToExpand = gapSize;
      let startOffset = 0;

      if (direction === 'top') {
        linesToExpand = Math.min(10, gapSize);
        startOffset = gapSize - linesToExpand;
      } else if (direction === 'bottom') {
        linesToExpand = Math.min(10, gapSize);
        startOffset = 0;
      }

      const expandedRows: DiffRow[] = [];
      for (let i = 0; i < linesToExpand; i++) {
        const currentOffset = startOffset + i;
        const newNo = gapStartNew + currentOffset;
        const oldNo = gapStartOld + currentOffset;
        const lineText = fileLines[newNo - 1] ?? '';
        expandedRows.push({
          oldLineNo: oldNo,
          newLineNo: newNo,
          oldText: lineText,
          newText: lineText,
          type: 'context',
        });
      }

      const newItems: DiffDisplayItem[] = [];
      if (direction === 'top' && startOffset > 0) {
        newItems.push({
          type: 'gap',
          gapSize: startOffset,
          gapStartOld,
          gapStartNew,
        });
      }
      newItems.push(...expandedRows);
      if (direction === 'bottom' && gapSize > linesToExpand) {
        newItems.push({
          type: 'gap',
          gapSize: gapSize - linesToExpand,
          gapStartOld: gapStartOld + linesToExpand,
          gapStartNew: gapStartNew + linesToExpand,
        });
      }

      next.splice(gapIndex, 1, ...newItems);
      return next;
    });
  };

  return (
    <div className="unified-diff-table">
      {items.map((row, idx) => {
        if (row.type === 'gap') {
          return (
            <div
              key={`gap-${row.gapStartOld}-${row.gapStartNew}`}
              className="unified-diff-row diff-gap"
              style={{
                display: 'grid',
                gridTemplateColumns: '7em 1fr',
                height: '36px',
                borderTop: '1px solid var(--border-color)',
                borderBottom: '1px solid var(--border-color)',
                backgroundColor: 'var(--bg-2, #f3f4f6)',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  borderRight: '1px solid var(--border-color)',
                  justifyContent: 'space-around',
                  alignItems: 'center',
                  padding: '0 4px',
                }}
              >
                <button
                  type="button"
                  onClick={() => expandGap(idx, 'bottom')}
                  style={{
                    fontSize: '9px',
                    padding: '2px 4px',
                    borderRadius: '3px',
                    border: '1px solid var(--border-color)',
                    background: 'var(--bg-1, #ffffff)',
                    color: 'var(--text-muted)',
                    cursor: 'pointer',
                    lineHeight: 1,
                    fontWeight: 600,
                  }}
                  title="Expand 10 lines down"
                >
                  +10
                </button>
                <button
                  type="button"
                  onClick={() => expandGap(idx, 'top')}
                  style={{
                    fontSize: '9px',
                    padding: '2px 4px',
                    borderRadius: '3px',
                    border: '1px solid var(--border-color)',
                    background: 'var(--bg-1, #ffffff)',
                    color: 'var(--text-muted)',
                    cursor: 'pointer',
                    lineHeight: 1,
                    fontWeight: 600,
                  }}
                  title="Expand 10 lines up"
                >
                  +10
                </button>
              </div>
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'center',
                  position: 'relative',
                  height: '100%',
                }}
              >
                <div
                  style={{
                    position: 'absolute',
                    left: 0,
                    right: 0,
                    top: '50%',
                    borderTop: '1px solid var(--border-color)',
                    zIndex: 1,
                  }}
                />
                <button
                  type="button"
                  onClick={() => expandGap(idx, 'all')}
                  style={{
                    position: 'relative',
                    zIndex: 2,
                    fontSize: '11px',
                    padding: '3px 10px',
                    borderRadius: '12px',
                    border: '1px solid var(--border-color)',
                    background: 'var(--bg-1, #ffffff)',
                    color: 'var(--text-muted)',
                    cursor: 'pointer',
                    fontWeight: 500,
                  }}
                >
                  +{row.gapSize} more lines
                </button>
              </div>
            </div>
          );
        }

        return (
          <div
            key={`${row.type}-${row.oldLineNo ?? 'x'}-${row.newLineNo ?? 'x'}-${idx}`}
            className={`unified-diff-row diff-${row.type}`}
          >
            <span className="unified-diff-lineno">{row.oldLineNo ?? ''}</span>
            <span className="unified-diff-lineno">{row.newLineNo ?? ''}</span>
            <span className="unified-diff-content">
              {row.type === 'add' ? row.newText : row.oldText}
            </span>
          </div>
        );
      })}
    </div>
  );
});
