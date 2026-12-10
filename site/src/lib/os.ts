import type { PlatformId } from '~/data/platforms';

export const osName: Record<PlatformId, string> = { linux: 'Linux', macos: 'macOS', windows: 'Windows' };

/** The visitor's desktop OS, or null on phones and unknown systems. */
export function detectOs(): PlatformId | null {
  const nav = navigator as Navigator & { userAgentData?: { platform?: string; mobile?: boolean } };
  if (nav.userAgentData?.mobile) return null;
  const p = (nav.userAgentData?.platform || navigator.platform || navigator.userAgent).toLowerCase();
  if (/android|iphone|ipad/.test(navigator.userAgent.toLowerCase())) return null;
  if (p.includes('mac')) return 'macos';
  if (p.includes('win')) return 'windows';
  if (p.includes('linux') || p.includes('x11')) return 'linux';
  return null;
}
