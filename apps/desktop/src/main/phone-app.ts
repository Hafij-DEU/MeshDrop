// SPDX-License-Identifier: GPL-3.0-only
// The PC's side of a phone app: what a click on one of its notifications opens.

/** Phone apps that work on a PC with the same account, and their web pages. */
const ON_PC: Record<string, string> = {
  whatsapp: 'https://web.whatsapp.com/',
  'whatsapp business': 'https://web.whatsapp.com/',
  telegram: 'https://web.telegram.org/a/',
  messenger: 'https://www.messenger.com/',
  instagram: 'https://www.instagram.com/',
  discord: 'https://discord.com/app',
};

export type PcApp = { id: string } | { url: string };

/** The installed PC app of the same name, else its web page; null when there is neither. */
export function pcAppFor(label: string, installed: readonly { id: string; name: string }[]): PcApp | null {
  const name = label.trim().toLowerCase();
  const url = Object.hasOwn(ON_PC, name) ? ON_PC[name]! : undefined;
  if (url === undefined) return null;
  const short = name.replace(/ business$/, '');
  const hit = installed.find((a) => [name, short, `${short} web`, `${short} desktop`].includes(a.name.trim().toLowerCase()));
  return hit ? { id: hit.id } : { url };
}
