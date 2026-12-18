import { memo, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import LoaderIcon from 'lucide-react/dist/esm/icons/loader.mjs';
import FileTextIcon from 'lucide-react/dist/esm/icons/file-text.mjs';
import ExternalLinkIcon from 'lucide-react/dist/esm/icons/external-link.mjs';
import { MarkdownContent } from '../chat/MarkdownContent';

interface DocumentTabProps {
  sessionId?: string | null;
  projectPath: string | undefined;
  relativePaths: string[];
  title: string;
  placeholderMessage: string;
}

const IMAGE_EXT_RE = /\.(png|jpe?g|webp|gif|bmp)$/i;
const MARKDOWN_EXT_RE = /\.(md|markdown|mdx)$/i;

function isAbsolutePath(candidate: string): boolean {
  return (
    candidate.startsWith('~/') ||
    candidate.startsWith('/') ||
    /^[A-Za-z]:[\\/]/.test(candidate)
  );
}

export const DocumentTab = memo(function DocumentTab({
  sessionId,
  projectPath,
  relativePaths,
  title,
  placeholderMessage,
}: DocumentTabProps) {
  const [content, setContent] = useState<string | null>(null);
  const [imageDataUrl, setImageDataUrl] = useState<string | null>(null);
  const [resolvedCandidate, setResolvedCandidate] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const pathsKey = relativePaths.join('\0');
  const pathsRef = useRef(relativePaths);
  pathsRef.current = relativePaths;

  useEffect(() => {
    let isMounted = true;
    setLoading(true);
    setContent(null);
    setImageDataUrl(null);
    setResolvedCandidate(null);
    const paths = pathsRef.current;

    const tryReadPaths = async () => {
      for (let i = 0; i < paths.length; i++) {
        if (!isMounted) return;
        const candidate = paths[i];
        if (!candidate) continue;

        if (IMAGE_EXT_RE.test(candidate)) {
          const fullPath = isAbsolutePath(candidate)
            ? candidate
            : projectPath
              ? `${projectPath}/${candidate}`
              : candidate;
          try {
            const dataUrl = await invoke<string>('read_attachment_data_url', { path: fullPath });
            if (isMounted) {
              setImageDataUrl(dataUrl);
              setResolvedCandidate(fullPath);
              setLoading(false);
            }
            return;
          } catch {
            // Fall through to next candidate
            continue;
          }
        }

        // Prefer session-aware resolution (handles bare `plan.md` in
        // `~/.agverse/sessions/<sid>/artifacts/`, legacy prompt folders, and
        // session-relative paths in worktrees / adhoc chats).
        if (sessionId) {
          try {
            const fileContent = await invoke<string>('read_session_file', {
              sessionId,
              path: candidate,
            });
            if (isMounted) {
              setContent(fileContent);
              setResolvedCandidate(candidate);
              setLoading(false);
            }
            return;
          } catch {
            // Try fallback below
          }
        }

        const isAbs = isAbsolutePath(candidate);
        if (!isAbs && !projectPath) {
          continue;
        }
        const fullPath = isAbs ? candidate : `${projectPath}/${candidate}`;
        try {
          const fileContent = await invoke<string>('read_file', { path: fullPath });
          if (isMounted) {
            setContent(fileContent);
            setResolvedCandidate(fullPath);
            setLoading(false);
          }
          return;
        } catch {
          // Try next candidate
        }
      }
      if (isMounted) {
        setContent(null);
        setImageDataUrl(null);
        setResolvedCandidate(null);
        setLoading(false);
      }
    };

    void tryReadPaths();

    return () => {
      isMounted = false;
    };
  }, [sessionId, projectPath, pathsKey]);

  const handleOpenExternal = () => {
    if (!resolvedCandidate) return;
    const target = isAbsolutePath(resolvedCandidate)
      ? resolvedCandidate
      : projectPath
        ? `${projectPath}/${resolvedCandidate}`
        : resolvedCandidate;
    void invoke('open_in_explorer', { path: target }).catch(() => undefined);
  };

  if (loading) {
    return (
      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          alignItems: 'center',
          justifyContent: 'center',
          height: '100%',
          gap: '12px',
          color: 'var(--text-muted)',
        }}
      >
        <LoaderIcon className="animate-spin" size={20} style={{ color: 'var(--accent)' }} />
        <span>Loading {title}...</span>
      </div>
    );
  }

  if (imageDataUrl) {
    return (
      <div
        className="document-tab-container"
        style={{ flex: 1, overflowY: 'auto', padding: '16px', display: 'flex', flexDirection: 'column', gap: '12px' }}
      >
        {resolvedCandidate && (
          <div className="document-tab-meta">
            <span className="document-tab-path" title={resolvedCandidate}>
              {resolvedCandidate}
            </span>
            <button
              type="button"
              className="icon-btn"
              onClick={handleOpenExternal}
              title="Open in Explorer"
            >
              <ExternalLinkIcon size={13} />
            </button>
          </div>
        )}
        <img
          src={imageDataUrl}
          alt={title}
          style={{ maxWidth: '100%', borderRadius: '8px', border: '1px solid var(--border-color)' }}
        />
      </div>
    );
  }

  if (content === null) {
    return (
      <div
        style={{
          display: 'flex',
          flexDirection: 'column',
          alignItems: 'center',
          justifyContent: 'center',
          height: '100%',
          padding: '24px',
          textAlign: 'center',
          color: 'var(--text-dim)',
          gap: '12px',
        }}
      >
        <FileTextIcon size={24} style={{ opacity: 0.5 }} />
        <div style={{ fontSize: '14px', fontWeight: 500, color: 'var(--text-muted)' }}>
          No {title} Found
        </div>
        <p style={{ fontSize: '12px', maxWidth: '280px', margin: 0, lineHeight: 1.5 }}>
          {placeholderMessage}
        </p>
      </div>
    );
  }

  const renderAsMarkdown =
    !resolvedCandidate || MARKDOWN_EXT_RE.test(resolvedCandidate) || MARKDOWN_EXT_RE.test(title);

  return (
    <div
      className="document-tab-container"
      style={{ flex: 1, overflowY: 'auto', padding: '16px', display: 'flex', flexDirection: 'column', gap: '10px' }}
    >
      {resolvedCandidate && (
        <div className="document-tab-meta">
          <span className="document-tab-path" title={resolvedCandidate}>
            {resolvedCandidate}
          </span>
          {isAbsolutePath(resolvedCandidate) && (
            <button
              type="button"
              className="icon-btn"
              onClick={handleOpenExternal}
              title="Open in Explorer"
            >
              <ExternalLinkIcon size={13} />
            </button>
          )}
        </div>
      )}
      {renderAsMarkdown ? (
        <div className="markdown-body" style={{ fontSize: '13.5px', lineHeight: 1.6 }}>
          <MarkdownContent content={content} />
        </div>
      ) : (
        <pre className="document-tab-plain">{content}</pre>
      )}
    </div>
  );
});
