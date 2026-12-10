/**
 * Real numbers from GitHub, fetched once per build (Railway shows live usage; so does Mico).
 * Any failure returns null and the page leaves that number out: nothing is invented.
 */
const API = 'https://api.github.com/repos/paoloose/mico-the-micophone';

async function get<T>(path: string): Promise<T | null> {
  try {
    const headers: Record<string, string> = { Accept: 'application/vnd.github+json', 'User-Agent': 'mico-site-build' };
    if (process.env.GITHUB_TOKEN) headers.Authorization = `Bearer ${process.env.GITHUB_TOKEN}`;
    const res = await fetch(`${API}${path}`, { headers, signal: AbortSignal.timeout(8000) });
    return res.ok ? ((await res.json()) as T) : null;
  } catch {
    return null;
  }
}

export interface RepoStats {
  stars: number | null;
  downloads: number | null;
  latest: string | null;
}

let cached: Promise<RepoStats> | null = null;

export function repoStats(): Promise<RepoStats> {
  cached ??= (async () => {
    if (process.env.MICO_SITE_OFFLINE) return { stars: null, downloads: null, latest: null };
    const [repo, releases] = await Promise.all([
      get<{ stargazers_count: number }>(''),
      get<{ tag_name: string; draft: boolean; prerelease: boolean; assets: { name: string; download_count: number }[] }[]>(
        '/releases?per_page=100',
      ),
    ]);
    const apps = releases?.filter((r) => r.tag_name.startsWith('v') && !r.draft) ?? null;
    return {
      stars: repo?.stargazers_count ?? null,
      // packages people installed: not checksums, not the plugin release
      downloads: apps
        ? apps.flatMap((r) => r.assets).filter((a) => /\.(deb|rpm|tar\.gz|dmg|exe)$/.test(a.name)).reduce((n, a) => n + a.download_count, 0)
        : null,
      latest: apps?.find((r) => !r.prerelease)?.tag_name ?? null,
    };
  })();
  return cached;
}
