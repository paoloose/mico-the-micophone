import { latest } from './site';

export type PlatformId = 'linux' | 'macos' | 'windows';

export interface Download {
  label: string;
  file: string;
  href: string;
  icon: string;
  how: string;
}

export interface Platform {
  id: PlatformId;
  name: string;
  icon: string;
  status: 'released' | 'preview';
  requires: string;
  downloads: Download[];
  checksums?: string;
  note?: string;
}

export const platforms: Platform[] = [
  {
    id: 'linux',
    name: 'Linux',
    icon: 'simple-icons:linux',
    status: 'released',
    requires: 'x86-64 with PipeWire. Built on Debian 12 (glibc 2.36).',
    checksums: `${latest}/SHA256SUMS`,
    downloads: [
      {
        label: 'Debian and Ubuntu',
        file: 'mico-linux-amd64.deb',
        href: `${latest}/mico-linux-amd64.deb`,
        icon: 'simple-icons:debian',
        how: 'sudo apt install ./mico-linux-amd64.deb',
      },
      {
        label: 'Fedora',
        file: 'mico-linux-x86_64.rpm',
        href: `${latest}/mico-linux-x86_64.rpm`,
        icon: 'simple-icons:fedora',
        how: 'sudo dnf install ./mico-linux-x86_64.rpm',
      },
      {
        label: 'Portable',
        file: 'mico-linux-x86_64.tar.gz',
        href: `${latest}/mico-linux-x86_64.tar.gz`,
        icon: 'ph:package',
        how: 'tar -xzf mico-linux-x86_64.tar.gz && ./mico/mico-gui',
      },
    ],
  },
  {
    id: 'macos',
    name: 'macOS',
    icon: 'simple-icons:apple',
    status: 'preview',
    requires: 'Apple silicon or Intel. App capture needs macOS 14.2.',
    checksums: `${latest}/mico-macos.dmg.sha256`,
    downloads: [
      {
        label: 'Disk image',
        file: 'mico-macos.dmg',
        href: `${latest}/mico-macos.dmg`,
        icon: 'simple-icons:apple',
        how: 'Open it and run Install Mico.pkg',
      },
    ],
    note: 'Unnotarized preview: the installer needs Open Anyway in System Settings once.',
  },
  {
    id: 'windows',
    name: 'Windows',
    icon: 'ph:windows-logo-fill',
    status: 'preview',
    requires: 'Windows 11, x64 or ARM64.',
    downloads: [
      {
        label: 'x64 installer',
        file: 'mico-windows-x86_64-setup.exe',
        href: `${latest}/mico-windows-x86_64-setup.exe`,
        icon: 'ph:windows-logo',
        how: 'Run the setup program',
      },
      {
        label: 'ARM64 installer',
        file: 'mico-windows-arm64-setup.exe',
        href: `${latest}/mico-windows-arm64-setup.exe`,
        icon: 'ph:windows-logo',
        how: 'Run the setup program',
      },
    ],
    note: 'Mico Mic appears as a USB microphone through the Microsoft-signed usbip-win2 driver. Windows may warn about the unsigned preview installer.',
  },
];
