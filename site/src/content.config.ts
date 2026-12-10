import { defineCollection } from 'astro:content';
import { z } from 'astro/zod';
import { registryLoader } from './lib/registry-loader';

const platform = z.enum(['linux-x86_64', 'macos', 'windows-x86_64', 'windows-arm64']);

const plugins = defineCollection({
  loader: registryLoader('../plugins'),
  schema: z.object({
    id: z.string(),
    name: z.string(),
    reference: z.string(),
    format: z.enum(['clap', 'lv2', 'ladspa', 'vst3']),
    publisher: z.string(),
    summary: z.string(),
    category: z.enum(['noise', 'gate', 'dynamics', 'eq', 'time', 'modulation', 'pitch', 'instrument', 'utility']),
    version: z.string(),
    license: z.string(),
    homepage: z.url(),
    tags: z.array(z.string()),
    featured: z.boolean(),
    bundled: z.boolean(),
    kind: z.enum(['crate', 'mirror', 'external']),
    platforms: z.array(platform),
    artifacts: z.array(
      z.object({
        platform,
        asset: z.string(),
        url: z.url(),
        upstream: z.url(),
        sha256: z.string().regex(/^[0-9a-f]{64}$/i),
        archive: z.enum(['zip', 'tar.gz', 'none']),
      }),
    ),
    links: z.array(z.object({ label: z.string(), url: z.url(), command: z.string().optional() })),
    presets: z.array(z.object({ id: z.string(), name: z.string() })),
    hasLicense: z.boolean(),
  }),
});

export const collections = { plugins };
