import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { _electron as electron, expect, test } from '@playwright/test';
import { appEnv, MAIN, openPage } from './util.ts';

test('the app starts on Home; its tiles and tabs lead to every page', async () => {
  const home = mkdtempSync(join(tmpdir(), 'md-e2e-'));
  const app = await electron.launch({ args: [MAIN], env: appEnv(home) });
  try {
    const win = await app.firstWindow();
    await expect(win).toHaveTitle('Reefora Drop');
    for (const tile of ['send', 'received', 'remote', 'find', 'watch', 'devices', 'mesh', 'settings']) await expect(win.locator(`[data-tile="${tile}"]`)).toBeVisible();
    await win.locator('[data-tile="remote"]').click();
    await expect(win.getByRole('heading', { name: 'Remote control & find' })).toBeVisible();
    // A page opened from Home goes back to Home, not to More.
    expect(await win.evaluate(() => (window as unknown as { __mdBack: () => boolean }).__mdBack())).toBe(true);
    await expect(win.locator('[data-tile="send"]')).toBeVisible();
    await win.locator('[data-tile="send"]').click();
    await expect(win.getByRole('heading', { name: 'Send to' })).toBeVisible();
    const nav = win.getByRole('navigation', { name: 'Pages' });
    for (const tab of ['Home', 'Send', 'Received']) await expect(nav.getByRole('button', { name: tab, exact: true })).toBeVisible();
    // every page sits in the sidebar, the settings split into pages of their own
    for (const page of ['Remote control & find', 'Shared mouse & keyboard', 'Phone as webcam', 'Sound between devices', 'Phone apps & screen', 'Add a device', 'Devices & Mesh', 'Transfer history', 'General', 'Clipboard', 'No Wi-Fi', 'About']) await expect(nav.getByRole('button', { name: page, exact: true })).toBeVisible();
    // Android's back button: a page → the More list → Home → not handled (the app goes to the background).
    await openPage(win, 'General');
    await expect(win.getByRole('heading', { name: 'General', exact: true })).toBeVisible();
    const back = () => win.evaluate(() => (window as unknown as { __mdBack: () => boolean }).__mdBack());
    expect(await back()).toBe(true);
    await expect(win.getByRole('heading', { name: 'More', exact: true })).toBeVisible();
    expect(await back()).toBe(true);
    await expect(win.locator('[data-tile="send"]')).toBeVisible();
    expect(await back()).toBe(false);
  } finally {
    await app.close();
    rmSync(home, { recursive: true, force: true });
  }
});

test('More has no Wi-Fi page: saved networks live in the Band Lock app now', async () => {
  const home = mkdtempSync(join(tmpdir(), 'md-e2e-'));
  const app = await electron.launch({ args: [MAIN], env: appEnv(home) });
  try {
    const win = await app.firstWindow();
    await expect(win.getByText('Starting…')).toHaveCount(0);
    const nav = win.getByRole('navigation', { name: 'Pages' });
    await expect(nav.getByRole('button', { name: 'Remote control & find', exact: true })).toBeVisible();
    await expect(nav.getByRole('button', { name: /^Wi-Fi/ })).toHaveCount(0);
  } finally {
    await app.close();
    rmSync(home, { recursive: true, force: true });
  }
});

test('the PC offers Android Desk (phone desktop) on Home and on its own page', async () => {
  const home = mkdtempSync(join(tmpdir(), 'md-e2e-'));
  const app = await electron.launch({ args: [MAIN], env: appEnv(home) });
  try {
    const win = await app.firstWindow();
    const tile = win.locator('[data-tile="androiddesk"]');
    await expect(tile).toBeVisible();
    await expect(tile).toContainText('Phone desktop');
    await expect(tile).toContainText('Android Desk');
    await win.evaluate(() => document.querySelector<HTMLDialogElement>('dialog.release-dialog[open]')?.close());
    await openPage(win, 'Phone apps & screen');
    const shape = win.getByRole('radiogroup', { name: 'New app windows' });
    await expect(shape.getByRole('radio', { name: /Portrait/ })).toBeVisible();
    await expect(shape.getByRole('radio', { name: /Landscape/ })).toBeVisible();
    const mode = win.getByRole('group', { name: 'App window mode' });
    const group = mode.getByRole('button', { name: 'App Group' });
    const standalone = mode.getByRole('button', { name: 'Standalone' });
    await expect(group).toHaveAttribute('aria-pressed', 'true');
    await standalone.click();
    await expect(standalone).toHaveAttribute('aria-pressed', 'true');
    await openPage(win, 'General');
    await openPage(win, 'Phone apps & screen');
    await expect(standalone).toHaveAttribute('aria-pressed', 'true');
  } finally {
    await app.close();
    rmSync(home, { recursive: true, force: true });
  }
});
