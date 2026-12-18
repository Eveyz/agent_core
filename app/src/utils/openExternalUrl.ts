/**
 * Open an external URL using Tauri's native opener plugin, falling back to
 * `window.open` when running outside Tauri (dev preview / tests).
 */
export async function openExternalUrl(url: string): Promise<void> {
  try {
    const { openUrl } = await import('@tauri-apps/plugin-opener');
    await openUrl(url);
  } catch {
    if (typeof window !== 'undefined') {
      window.open(url, '_blank', 'noopener,noreferrer');
    }
  }
}
