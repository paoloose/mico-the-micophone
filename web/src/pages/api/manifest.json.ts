import type { APIRoute } from 'astro';
import { catalog } from '../../lib/catalog';

export const GET: APIRoute = async () => Response.json(await catalog(), {
  headers: { 'Cache-Control': 'public, max-age=300' },
});
