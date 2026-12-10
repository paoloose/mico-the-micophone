/** Plugin categories, each drawn in one of the app's cable colours. */
export const categories = {
  noise: { label: 'Noise suppression', color: 'var(--cable-effects)' },
  gate: { label: 'Gate', color: 'var(--cable-inputs)' },
  dynamics: { label: 'Dynamics', color: 'var(--cable-utilities)' },
  eq: { label: 'EQ', color: 'var(--cable-outputs)' },
  time: { label: 'Delay and time', color: 'var(--cable-sources)' },
  modulation: { label: 'Modulation', color: 'var(--cable-utilities)' },
  pitch: { label: 'Pitch', color: 'var(--cable-inputs)' },
  instrument: { label: 'Instrument', color: 'var(--live)' },
  utility: { label: 'Utility', color: 'var(--cable-outputs)' },
} as const;

export type Category = keyof typeof categories;

export const formats: Record<string, string> = {
  clap: 'CLAP',
  lv2: 'LV2',
  ladspa: 'LADSPA',
  vst3: 'VST3',
};

export const platformNames: Record<string, string> = {
  'linux-x86_64': 'Linux',
  macos: 'macOS',
  'windows-x86_64': 'Windows x64',
  'windows-arm64': 'Windows ARM64',
};
