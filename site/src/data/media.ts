/**
 * Screenshots and recordings the site expects. Until a file exists in src/assets/media/,
 * MediaSlot shows this description in its place. The same list is in site/MEDIA.md.
 */
export interface Media {
  id: string;
  what: string;
  size: string;
  kind: 'image' | 'video';
}

export const media: Record<string, Media> = {
  'patch-closeup': {
    id: 'patch-closeup',
    what: 'A close, slightly angled crop of the Patch: Microphone → RNNoise → Input Sensitivity → Mico Mic, cables lit, meters moving. Dark theme.',
    size: '2400×1200 webp, or a 6–8 s seamless mp4 loop',
    kind: 'video',
  },
  'show-soundboard': {
    id: 'show-soundboard',
    what: 'The Soundboard tab: a bank of colourful emoji pads, one playing with its Now playing card and waveform.',
    size: '1600×1000 webp',
    kind: 'image',
  },
  'show-effects': {
    id: 'show-effects',
    what: 'Add menu open on the Patch with "noise" typed, RNNoise and DeepFilter highlighted; or Input Sensitivity with Test mic on.',
    size: '1600×1000 webp',
    kind: 'image',
  },
  'show-apps': {
    id: 'show-apps',
    what: 'An Application module (for example Spotify) wired to Mico Mic next to the Microphone, with "Only to Mico" on.',
    size: '1600×1000 webp',
    kind: 'image',
  },
  'show-modulation': {
    id: 'show-modulation',
    what: 'An LFO module modulating a plugin control, its From/To range visible and the control moving.',
    size: '1600×1000 webp, or a 4–6 s mp4 loop',
    kind: 'video',
  },
  'platform-linux': {
    id: 'platform-linux',
    what: 'Mico on a GNOME or KDE desktop, Google Meet open beside it with Mico Mic selected.',
    size: '1920×1200 webp',
    kind: 'image',
  },
  'platform-macos': {
    id: 'platform-macos',
    what: 'Mico on macOS with the menu bar visible, Discord open beside it with Mico Mic selected.',
    size: '1920×1200 webp',
    kind: 'image',
  },
  'platform-windows': {
    id: 'platform-windows',
    what: 'Mico on Windows 11, Zoom audio settings open beside it with Mico Mic selected.',
    size: '1920×1200 webp',
    kind: 'image',
  },
  'og-image': {
    id: 'og-image',
    what: 'Social card: the Mico mark and "The microphone you can patch." over the visualizer.',
    size: '1200×630 png',
    kind: 'image',
  },
};
