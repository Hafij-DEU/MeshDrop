// SPDX-License-Identifier: GPL-3.0-only
// The PC's side of a phone app: what a click on one of its notifications opens.

import type { PhoneAppsView } from '../shared/api.ts';

/**
 * Phone apps that work on a PC with the same account, and their web pages. `ids`: their Android package names, which a
 * phone sends instead of the name when Android hides the app from MeshDrop (phones before 0.13.6).
 */
const ON_PC: readonly { key: string; name: string; url: string; ids: readonly string[] }[] = [
  { key: 'whatsapp', name: 'WhatsApp', url: 'https://web.whatsapp.com/', ids: ['com.whatsapp', 'com.whatsapp.w4b'] },
  { key: 'telegram', name: 'Telegram', url: 'https://web.telegram.org/a/', ids: ['org.telegram.messenger', 'org.telegram.messenger.web'] },
  { key: 'messenger', name: 'Messenger', url: 'https://www.messenger.com/', ids: ['com.facebook.orca'] },
  { key: 'instagram', name: 'Instagram', url: 'https://www.instagram.com/', ids: ['com.instagram.android'] },
  { key: 'discord', name: 'Discord', url: 'https://discord.com/app', ids: ['com.discord'] },
];

/** An installed app: its .desktop id, name and Exec line, and whether it is a web browser. */
export interface InstalledApp { id: string; name: string; exec: string; browser: boolean }

/** Start an app by its .desktop id, with a page when `url` is there; without an id, the default browser opens `url`. */
export type PcApp = { id: string; url?: string } | { url: string };

/** What an Exec line starts: the program, or the app's id when Flatpak starts it. */
function program(exec: string): string {
  const words = exec.match(/"[^"]*"|\S+/g)?.map((w) => w.replace(/^"|"$/g, '')) ?? [];
  while (words[0] === 'env' || /^\w+=/.test(words[0] ?? '')) words.shift();
  const name = words[0]?.split('/').pop() ?? '';
  return name === 'flatpak' ? (words.find((w, i) => i > 1 && /^[\w-]+(\.[\w-]+)+$/.test(w)) ?? name) : name;
}

/** For comparing app names: WhatsApp Business has a no-break space in its name, and names may hold invisible marks. */
const plain = (name: string) => name.replace(/\p{Cf}/gu, '').replace(/\s+/g, ' ').trim().toLowerCase();

const named = (key: string, installed: readonly InstalledApp[]) =>
  installed.filter((a) => [key, `${key} web`, `${key} desktop`, `${key} business`].includes(plain(a.name)));

/**
 * What a click on a notification of the phone app `label` (its name or package name) opens on this PC; null: nothing of that app.
 * `browsers` holds the browser chosen per app. With one: the app's shortcut made by that browser, else its page there.
 * Without, or when that browser is gone: the installed app of the same name, else its page in the default browser.
 */
export function pcAppFor(label: string, installed: readonly InstalledApp[], browsers: Readonly<Record<string, string>> = {}): PcApp | null {
  const name = plain(label).replace(/^whatsapp business$/, 'whatsapp');
  const app = ON_PC.find((a) => a.key === name || a.ids.includes(name));
  if (!app) return null;
  const same = named(app.key, installed);
  const browser = installed.find((a) => a.browser && a.id === browsers[app.key]);
  if (browser) {
    const its = same.find((a) => program(a.exec) === program(browser.exec));
    return its ? { id: its.id } : { id: browser.id, url: app.url };
  }
  return same[0] ? { id: same[0].id } : { url: app.url };
}

/** What the settings page offers. */
export function phoneAppsView(installed: readonly InstalledApp[]): PhoneAppsView {
  return {
    apps: ON_PC.map(({ key, name }) => ({ key, name, installed: named(key, installed)[0]?.name })),
    browsers: installed.filter((a) => a.browser).map(({ id, name }) => ({ id, name })),
  };
}
