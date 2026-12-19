// Light, dark (plain, midnight blue or true black), or the system's choice (the default). The
// resolved theme goes on <html data-theme> and a dark shade on <html data-shade>, which styles.css
// keys its colours on; the choice is kept per device.
import { mark } from './i18n.ts';

export type ThemeChoice = 'system' | 'light' | 'dark' | 'midnight' | 'black';
const CHOICES: ThemeChoice[] = ['light', 'dark', 'midnight', 'black'];

/** Every choice with its name, for Settings and the corner switch. */
export const THEMES: [ThemeChoice, string][] = [
  ['system', mark('System')],
  ['light', mark('Light')],
  ['dark', mark('Dark')],
  ['midnight', mark('Midnight')],
  ['black', mark('Black')],
];

export const hasThemedTitleBar = new URLSearchParams(location.search).get('titlebar') === '1';

const KEY = 'md.theme';
const listeners = new Set<() => void>();
const dark = matchMedia('(prefers-color-scheme: dark)');

export function themeChoice(): ThemeChoice {
  try {
    const v = localStorage.getItem(KEY);
    return (CHOICES as (string | null)[]).includes(v) ? (v as ThemeChoice) : 'system';
  } catch {
    return 'system';
  }
}

function apply(): void {
  const c = themeChoice();
  const root = document.documentElement;
  const system = window.meshdrop?.systemTheme?.() ?? (dark.matches ? 'dark' : 'light');
  root.dataset.theme = c === 'system' ? system : c === 'light' ? 'light' : 'dark';
  if (c === 'midnight' || c === 'black') root.dataset.shade = c;
  else delete root.dataset.shade;
  if (hasThemedTitleBar) {
    const colors = getComputedStyle(root);
    void window.meshdrop?.setTitleBarColors?.(
      colors.getPropertyValue('--panel').trim(),
      colors.getPropertyValue('--text').trim(),
    ).catch(() => {});
  }
}

export function setThemeChoice(c: ThemeChoice): void {
  try {
    if (c === 'system') localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, c);
  } catch {
    // no storage: the choice lasts until the window closes
  }
  apply();
  for (const f of listeners) f();
}

/** Called after the theme changes here or in another window. */
export function onThemeChange(f: () => void): () => void {
  listeners.add(f);
  return () => listeners.delete(f);
}

apply();
dark.addEventListener('change', apply);
window.addEventListener('meshdrop-system-theme', apply);

// Colour palette: the accent and gradient colours, also kept per device (<html data-palette>).
// 'system' follows the computer's OS accent color (Ubuntu GNOME accent-color / Windows / macOS).
export const PALETTES = ['system', 'aurora', 'ocean', 'sunset', 'forest', 'candy', 'neon', 'graphite'] as const;
export type Palette = (typeof PALETTES)[number];
const PKEY = 'md.palette';

function clearSystemAccentVars(): void {
  const s = document.documentElement.style;
  for (const v of ['--accent-l', '--accent-d', '--c1', '--c2', '--c3']) s.removeProperty(v);
}

export async function applySystemAccent(): Promise<void> {
  if (palette() !== 'system') {
    clearSystemAccentVars();
    return;
  }
  try {
    const acc = await window.meshdrop?.systemAccentColor?.();
    if (!acc || palette() !== 'system') return;
    const s = document.documentElement.style;
    s.setProperty('--accent-l', acc.light);
    s.setProperty('--accent-d', acc.dark);
    s.setProperty('--c1', acc.c1);
    s.setProperty('--c2', acc.c2);
    s.setProperty('--c3', acc.c3);
  } catch {
    // Fallback to default CSS variables if OS accent lookup is unavailable.
  }
}

export function palette(): Palette {
  try {
    const v = localStorage.getItem(PKEY);
    return (PALETTES as readonly string[]).includes(v ?? '') ? (v as Palette) : 'system';
  } catch {
    return 'system';
  }
}

export function setPalette(p: Palette): void {
  try {
    if (p === 'system') localStorage.removeItem(PKEY);
    else localStorage.setItem(PKEY, p);
  } catch {
    // no storage: the choice lasts until the window closes
  }
  document.documentElement.dataset.palette = p;
  if (p === 'system') void applySystemAccent();
  else clearSystemAccentVars();
}

document.documentElement.dataset.palette = palette();
if (palette() === 'system') void applySystemAccent();
window.addEventListener('focus', () => {
  if (palette() === 'system') void applySystemAccent();
});

// Another window (the clipboard picker, the main window) changed a choice: follow it.
window.addEventListener('storage', (e) => {
  if (e.key === KEY || e.key === null) {
    apply();
    for (const f of listeners) f();
  }
  if (e.key === PKEY || e.key === null) {
    const p = palette();
    document.documentElement.dataset.palette = p;
    if (p === 'system') void applySystemAccent();
    else clearSystemAccentVars();
  }
});
