# Screenshots and recordings for the site

Drop each file in `src/assets/media/` with the name below; the page picks it up on the next
build (or instantly under `npm run dev`). Until then a placeholder shows the description.
Images: `.webp`, `.png`, `.jpg` or `.avif` (Astro resizes them). Videos: `.mp4`, muted,
seamless loops. Use the dark theme in Mico for every shot.

| File name | What it shows | Size |
|---|---|---|
| `patch-closeup` | A close, slightly angled crop of the Patch: Microphone → RNNoise → Input Sensitivity → Mico Mic, cables lit, meters moving. Shown tilted under the intro paragraph. | 2400×1200 webp, or a 6–8 s mp4 loop |
| `show-soundboard` | The Soundboard tab: a bank of colourful emoji pads, one playing with its Now playing card and waveform. Portrait crop beside the Soundboard chapter. | 1200×1500 webp (4:5) |
| `show-modulation` | An LFO moving a plugin control, its From/To range visible; or Vital wired to the Vocoder. Portrait crop beside the Apps chapter. | 1200×1500 webp, or a 4–6 s mp4 loop (4:5) |
| `platform-linux` | Mico on a GNOME or KDE desktop, Google Meet open beside it with Mico Mic selected. | 1920×1200 webp |
| `platform-macos` | Mico on macOS, Discord open beside it with Mico Mic selected. | 1920×1200 webp |
| `platform-windows` | Mico on Windows 11, Zoom's audio settings beside it with Mico Mic selected. | 1920×1200 webp |
| `og-image` | Social card: the Mico mark and "The microphone you can patch." over the visualizer. Put it in `public/og.png` instead. | 1200×630 png |

Plugin pages can show their own media later from `plugins/<id>/media/`.

## What is not a screenshot

These are live on the page and need no files:

- **The hero window** is markup (`src/components/stage/HeroWindow.astro`): real module
  colours and cables, meters that follow the page's audio, six playable pads (keys 1–6), and
  four views (Patch, Soundboard, Effects, Terminal) picked from the dock under it.
- **The visualizer** (`src/lib/visualizer.ts`) is a WebGL2 shader fed by the page's audio:
  the pads, or the visitor's own microphone when they press *Use my microphone*.
- **The pad sounds** are synthesised with Web Audio (`src/lib/audio.ts`); there are no
  sample files to license.
- **Plugin icons** are LED dot-matrix glyphs (`src/lib/glyphs.ts`), one per category.
- **The numbers** under the registry chapter come from GitHub at build time, and each one
  appears only once it means something (1,000 downloads, 50 stars).
