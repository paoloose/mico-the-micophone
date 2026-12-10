# Mico's website

A static [Astro](https://astro.build) site. It reads the plugin registry (`../plugins/`) and
the install scripts (`../scripts/install/`) at build time, so it needs no server.

```sh
npm ci
npm run dev       # http://localhost:4321, reloads on edits to plugins/ too
npm run check     # types and templates
npm run build     # into dist/
```

`SITE_URL` sets where the build is served (canonical and og:url), for example
`SITE_URL=https://mico.paoloose.site npm run build`. `.github/workflows/site.yml` builds
every change and deploys to the Cloudflare Pages project `mico` with wrangler on pushes to
main, which needs the repository secret `CLOUDFLARE_API_TOKEN`.

- `src/styles/tokens.css`: the design system (colours, type, space, motion). `/design`
  shows every token and component.
- `src/components/sections/`: the home page, one file per section, in page order in
  `src/pages/index.astro`.
- `src/components/stage/`, `src/lib/audio.ts`, `src/lib/visualizer.ts`: the live window, the
  pads and the visualizer.
- `src/lib/registry-loader.ts`: the `plugins` content collection.
- `MEDIA.md`: the screenshots and recordings the page expects.
