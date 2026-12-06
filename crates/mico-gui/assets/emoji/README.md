# Offline pad emoji

`names.tsv` contains the fully qualified sequences and names from [Unicode Emoji 16.0
test data](https://www.unicode.org/Public/emoji/16.0/emoji-test.txt), in published order.
The corresponding 32 × 32 atlas cells are arranged in row-major order, 64 per row, using
[Noto Color Emoji](https://github.com/googlefonts/noto-emoji). Whole sequences are shaped
before rasterization so skin tones, flags and zero-width joiner combinations occupy one
cell. See the Unicode and Noto license files in this directory.
