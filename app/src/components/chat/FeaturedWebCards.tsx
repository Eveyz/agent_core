import { useCallback, useEffect, useMemo, useRef, useState, memo } from 'react';
import ChevronRightIcon from 'lucide-react/dist/esm/icons/chevron-right.mjs';
import ChevronLeftIcon from 'lucide-react/dist/esm/icons/chevron-left.mjs';
import { invoke } from '@tauri-apps/api/core';
import { openExternalUrl } from '../../utils/openExternalUrl';
import {
  featuredWebSources,
  formatRelativePublishedAt,
  type WebSource,
} from './webSources';

/** Bounded LRU in-memory cache + in-flight dedup so scrolling & prefetch never fire duplicate IPCs. */
const MAX_PREVIEW_IMAGE_CACHE = 200;
const previewImageCache = new Map<string, string | null>();
const inFlightPreviewImages = new Map<string, Promise<string | null>>();

function setPreviewImageCache(pageUrl: string, value: string | null): void {
  if (previewImageCache.has(pageUrl)) {
    previewImageCache.delete(pageUrl);
  } else if (previewImageCache.size >= MAX_PREVIEW_IMAGE_CACHE) {
    const oldest = previewImageCache.keys().next().value;
    if (oldest !== undefined) previewImageCache.delete(oldest);
  }
  previewImageCache.set(pageUrl, value);
}

function resolvePreviewImage(pageUrl: string): Promise<string | null> {
  if (previewImageCache.has(pageUrl)) {
    const hit = previewImageCache.get(pageUrl) ?? null;
    previewImageCache.delete(pageUrl);
    previewImageCache.set(pageUrl, hit);
    return Promise.resolve(hit);
  }
  const existing = inFlightPreviewImages.get(pageUrl);
  if (existing) return existing;
  const req = invoke<string | null>('resolve_page_image', { url: pageUrl })
    .then((image) => {
      setPreviewImageCache(pageUrl, image);
      return image;
    })
    .catch(() => null)
    .finally(() => {
      inFlightPreviewImages.delete(pageUrl);
    });
  inFlightPreviewImages.set(pageUrl, req);
  return req;
}

function SourceCard({ source }: { source: WebSource }) {
  const [resolvedImage, setResolvedImage] = useState<string | null>(
    source.imageUrl || previewImageCache.get(source.url) || null,
  );
  const [imageFailed, setImageFailed] = useState(false);
  const when = formatRelativePublishedAt(source.publishedAt);

  useEffect(() => {
    if (source.imageUrl) {
      setResolvedImage(source.imageUrl);
      setImageFailed(false);
      return;
    }
    const cached = previewImageCache.get(source.url);
    if (cached !== undefined) {
      setResolvedImage(cached);
      return;
    }
    let cancelled = false;
    void resolvePreviewImage(source.url).then((image) => {
      if (!cancelled) {
        setResolvedImage(image);
        setImageFailed(false);
      }
    });
    return () => {
      cancelled = true;
    };
  }, [source.imageUrl, source.url]);

  const onClick = useCallback(() => {
    void openExternalUrl(source.url);
  }, [source.url]);

  const showCover = !!resolvedImage && !imageFailed;

  return (
    <button type="button" className="web-source-card" onClick={onClick} title={source.url}>
      <div className={`web-source-card-thumb${showCover ? ' has-cover' : ''}`}>
        {showCover ? (
          <img
            className="web-source-card-cover"
            src={resolvedImage!}
            alt=""
            loading="lazy"
            referrerPolicy="no-referrer"
            onError={() => setImageFailed(true)}
          />
        ) : source.faviconUrl ? (
          <img
            className="web-source-card-favicon-large"
            src={source.faviconUrl}
            alt=""
            loading="lazy"
            referrerPolicy="no-referrer"
          />
        ) : (
          <div className="web-source-card-thumb-fallback" />
        )}
      </div>
      <div className="web-source-card-body">
        <div className="web-source-card-site">
          {source.faviconUrl && (
            <img
              className="web-source-card-favicon"
              src={source.faviconUrl}
              alt=""
              loading="lazy"
              referrerPolicy="no-referrer"
            />
          )}
          <span>{source.siteName || 'Web'}</span>
        </div>
        <div className="web-source-card-title">{source.title}</div>
        {when && <div className="web-source-card-meta">{when}</div>}
      </div>
    </button>
  );
}

export const FeaturedWebCards = memo(function FeaturedWebCards({
  sources,
}: {
  sources: WebSource[];
}) {
  const featured = useMemo(() => featuredWebSources(sources), [sources]);
  const featuredUrls = useMemo(() => featured.map((s) => s.url).join('|'), [featured]);
  const scrollerRef = useRef<HTMLDivElement>(null);

  const scrollBy = useCallback((dir: 1 | -1) => {
    const el = scrollerRef.current;
    if (!el) return;
    el.scrollBy({ left: dir * 220, behavior: 'smooth' });
  }, []);

  // Prefetch og:images for featured cards as soon as the strip mounts.
  useEffect(() => {
    for (const source of featured) {
      if (source.imageUrl || previewImageCache.has(source.url)) continue;
      void resolvePreviewImage(source.url);
    }
  }, [featured, featuredUrls]);

  if (featured.length === 0) return null;

  return (
    <div className="web-source-cards">
      <div className="web-source-cards-track" ref={scrollerRef}>
        {featured.map((source) => (
          <SourceCard key={`${source.callId}:${source.url}`} source={source} />
        ))}
      </div>
      {featured.length > 2 && (
        <>
          <button
            type="button"
            className="web-source-cards-nav web-source-cards-nav-left"
            onClick={() => scrollBy(-1)}
            aria-label="Previous sources"
          >
            <ChevronLeftIcon size={14} />
          </button>
          <button
            type="button"
            className="web-source-cards-nav web-source-cards-nav-right"
            onClick={() => scrollBy(1)}
            aria-label="More sources"
          >
            <ChevronRightIcon size={14} />
          </button>
        </>
      )}
    </div>
  );
});
