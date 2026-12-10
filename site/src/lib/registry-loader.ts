/**
 * Reads Mico's plugin registry (`plugins/<id>/plugin.toml` and `README.md` in the
 * repository) into the `plugins` collection. In `astro dev`, editing a manifest or README
 * reloads that plugin's pages. The Rust crate `mico-registry` validates the same files in CI;
 * this only mirrors the fields the site shows.
 */
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Loader, LoaderContext } from 'astro/loaders';
import { parse } from 'smol-toml';

const RELEASE_BASE = 'https://github.com/paoloose/mico-the-micophone/releases/download/plugins/';

export function registryLoader(dir: string): Loader {
  const root = resolve(fileURLToPath(new URL('../../', import.meta.url)), dir);

  async function loadOne(ctx: LoaderContext, id: string) {
    const folder = join(root, id);
    const manifestPath = join(folder, 'plugin.toml');
    if (!existsSync(manifestPath)) {
      ctx.store.delete(id);
      return;
    }
    const manifest = parse(readFileSync(manifestPath, 'utf8')) as Record<string, any>;
    const readmePath = join(folder, 'README.md');
    const readme = existsSync(readmePath) ? readFileSync(readmePath, 'utf8') : '';
    const artifacts = (manifest.artifacts ?? []).map((a: Record<string, any>) => ({
      platform: a.platform,
      asset: a.asset,
      url: RELEASE_BASE + a.asset,
      upstream: a.upstream,
      sha256: a.sha256,
      archive: a.archive ?? 'zip',
    }));
    const raw = {
      id: manifest.id,
      name: manifest.name,
      reference: manifest.reference,
      format: String(manifest.reference).split(':')[0],
      publisher: manifest.publisher,
      summary: manifest.summary,
      category: manifest.category,
      version: manifest.version,
      license: manifest.license,
      homepage: manifest.homepage,
      tags: manifest.tags ?? [],
      featured: manifest.featured ?? false,
      bundled: manifest.bundled ?? false,
      kind: manifest.source?.kind,
      platforms: manifest.source?.platforms ?? [],
      artifacts,
      links: manifest.links ?? [],
      presets: (manifest.presets ?? []).map((p: Record<string, any>) => ({ id: p.id, name: p.name })),
      hasLicense: existsSync(join(folder, 'LICENSE')),
    };
    if (raw.id !== id) {
      throw new Error(`plugins/${id}: the folder must be named after the id '${raw.id}'`);
    }
    const data = await ctx.parseData({ id, data: raw });
    const digest = ctx.generateDigest(readFileSync(manifestPath, 'utf8') + readme);
    ctx.store.set({
      id,
      data,
      body: readme,
      digest,
      filePath: relative(process.cwd(), manifestPath),
      rendered: await ctx.renderMarkdown(readme),
    });
  }

  return {
    name: 'mico-registry',
    async load(ctx) {
      const ids = readdirSync(root, { withFileTypes: true })
        .filter((e) => e.isDirectory() && existsSync(join(root, e.name, 'plugin.toml')))
        .map((e) => e.name);
      const keep = new Set(ids);
      for (const old of ctx.store.keys()) if (!keep.has(old)) ctx.store.delete(old);
      for (const id of ids) await loadOne(ctx, id);

      ctx.watcher?.add(root);
      ctx.watcher?.on('all', async (_event, path) => {
        const rel = relative(root, path);
        if (rel.startsWith('..')) return;
        const [id, file] = rel.split(sep);
        if (id && (file === 'plugin.toml' || file === 'README.md' || file === 'LICENSE')) {
          ctx.logger.info(`reloading plugins/${id}`);
          await loadOne(ctx, id);
        }
      });
    },
  };
}
