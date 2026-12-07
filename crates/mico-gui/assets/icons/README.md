# Phosphor Regular icons

These are 64 × 64 alpha masks from the local icons-for-agents Phosphor collection
(`phosphor/assets/regular/<name>.svg`). The desktop app tints them at draw time.
See LICENSE for attribution and terms.

To regenerate a mask from an upstream SVG:

```sh
sed 's/currentColor/white/; s/viewBox=/width="256" height="256" viewBox=/' source.svg |
  magick -background none svg:- -resize 64x64 PNG32:icon.png
```
