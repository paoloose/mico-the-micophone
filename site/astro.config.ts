import { defineConfig } from 'astro/config';
import icon from 'astro-icon';

// SITE_URL sets where the build is served (https://mico.paoloose.site in CI, the
// Cloudflare Pages project `mico`); BASE_PATH defaults to the root.
export default defineConfig({
  site: process.env.SITE_URL || undefined,
  base: process.env.BASE_PATH || '/',
  trailingSlash: 'ignore',
  output: 'static',
  integrations: [
    icon(),
  ],
  vite: {
    // The plugin registry and install scripts live outside the site.
    server: { fs: { allow: ['..'] } },
  },
});
