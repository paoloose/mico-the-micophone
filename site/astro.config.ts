import { defineConfig } from 'astro/config';
import icon from 'astro-icon';

// Hosting is not decided yet: SITE_URL and BASE_PATH set where the build is served
// (for example https://paoloose.github.io and /mico-the-micophone for a project page).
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
