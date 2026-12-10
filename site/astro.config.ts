import { defineConfig } from 'astro/config';
import icon from 'astro-icon';
import { siteUrl } from './src/data/site';

// siteUrl is where the build is served (canonical and og:url); SITE_URL overrides it
// for an unusual host, BASE_PATH defaults to the root.
export default defineConfig({
  site: process.env.SITE_URL || siteUrl,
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
