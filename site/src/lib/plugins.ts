import type { CollectionEntry } from 'astro:content';
import { categories } from './categories';
import type { GlyphName } from './glyphs';

export type Plugin = CollectionEntry<'plugins'>;

export function glyphFor(p: Plugin['data']): GlyphName {
  return p.category as GlyphName;
}

export function colorFor(p: Plugin['data']): string {
  return categories[p.category].color;
}

/** Desktop OS families a plugin installs on with `mico plugin install` (or ships with Mico). */
export function osFamilies(p: Plugin['data']): ('linux' | 'macos' | 'windows')[] {
  const platforms = p.bundled ? ['linux-x86_64', 'macos', 'windows-x86_64'] : [...p.platforms, ...p.artifacts.map((a) => a.platform)];
  const out = new Set<'linux' | 'macos' | 'windows'>();
  for (const pl of platforms) out.add(pl.startsWith('linux') ? 'linux' : pl === 'macos' ? 'macos' : 'windows');
  return (['linux', 'macos', 'windows'] as const).filter((o) => out.has(o));
}

export function howToGet(p: Plugin['data']): { kind: 'bundled' | 'install' | 'external'; text: string } {
  if (p.bundled) return { kind: 'bundled', text: 'Ships with Mico' };
  if (p.kind === 'external') return { kind: 'external', text: 'Install it yourself' };
  return { kind: 'install', text: `mico plugin install ${p.id}` };
}

export const osIcon = { linux: 'simple-icons:linux', macos: 'simple-icons:apple', windows: 'ph:windows-logo-fill' } as const;
export const osLabel = { linux: 'Linux', macos: 'macOS', windows: 'Windows' } as const;

/** Bundled first, then featured, then by name. */
export function sortPlugins(list: Plugin[]): Plugin[] {
  return [...list].sort(
    (a, b) =>
      Number(b.data.bundled) - Number(a.data.bundled) ||
      Number(b.data.featured) - Number(a.data.featured) ||
      a.data.name.localeCompare(b.data.name),
  );
}
