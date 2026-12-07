import { memo, useState } from "react";
import ChevronDownIcon from "lucide-react/dist/esm/icons/chevron-down.mjs";
import ChevronRightIcon from "lucide-react/dist/esm/icons/chevron-right.mjs";
import ClipboardListIcon from "lucide-react/dist/esm/icons/clipboard-list.mjs";
import type { RoomBoard } from "../../../features/agents/types";

export function roomBoardHasContent(board: RoomBoard | null | undefined): board is RoomBoard {
  if (!board) return false;
  return Boolean(
    board.goal?.trim() ||
      board.status?.trim() ||
      board.decisions?.length ||
      board.open_questions?.length ||
      board.notes?.length ||
      board.artifacts?.length,
  );
}

export interface RoomBoardBarProps {
  board: RoomBoard | null;
}

export const RoomBoardBar = memo(function RoomBoardBar({ board }: RoomBoardBarProps) {
  const [expanded, setExpanded] = useState(false);

  if (!roomBoardHasContent(board)) {
    return null;
  }

  const summaryBits: string[] = [];
  if (board.status) summaryBits.push(board.status);
  if (board.decisions.length) summaryBits.push(`${board.decisions.length} decisions`);
  if (board.open_questions.length) summaryBits.push(`${board.open_questions.length} open`);
  if (board.artifacts.length) summaryBits.push(`${board.artifacts.length} files`);

  return (
    <section className="agent-room-board" data-testid="channel-room-board">
      <button
        type="button"
        className="agent-room-board-toggle"
        onClick={() => setExpanded((v) => !v)}
        aria-expanded={expanded}
      >
        <ClipboardListIcon size={14} />
        <span className="agent-room-board-title">
          {board.goal ? `Board: ${board.goal}` : "Shared Room Board"}
        </span>
        {summaryBits.length > 0 && (
          <span className="agent-room-board-meta">{summaryBits.join(" · ")}</span>
        )}
        {expanded ? <ChevronDownIcon size={14} /> : <ChevronRightIcon size={14} />}
      </button>

      {expanded && (
        <div className="agent-room-board-body">
          {board.decisions.length > 0 && (
            <div className="agent-room-board-section">
              <strong>Decisions</strong>
              <ul>
                {board.decisions.map((item, idx) => (
                  <li key={`d-${idx}`}>{item}</li>
                ))}
              </ul>
            </div>
          )}
          {board.open_questions.length > 0 && (
            <div className="agent-room-board-section">
              <strong>Open Questions</strong>
              <ul>
                {board.open_questions.map((item, idx) => (
                  <li key={`q-${idx}`}>{item}</li>
                ))}
              </ul>
            </div>
          )}
          {board.notes.length > 0 && (
            <div className="agent-room-board-section">
              <strong>Shared Notes</strong>
              <ul>
                {board.notes.map((item, idx) => (
                  <li key={`n-${idx}`}>{item}</li>
                ))}
              </ul>
            </div>
          )}
          {board.artifacts.length > 0 && (
            <div className="agent-room-board-section">
              <strong>Artifacts</strong>
              <div className="agent-room-board-artifacts">
                {board.artifacts.map((path) => (
                  <code key={path}>{path}</code>
                ))}
              </div>
            </div>
          )}
          {board.updated_by && (
            <div className="agent-room-board-footer">Updated by {board.updated_by}</div>
          )}
        </div>
      )}
    </section>
  );
});
