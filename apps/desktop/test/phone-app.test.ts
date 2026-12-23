import { describe, expect, it } from 'vitest';
import { pcAppFor, phoneAppsView, type InstalledApp } from '../src/main/phone-app.ts';

const app = (id: string, name: string, exec = id, browser = false): InstalledApp => ({ id, name, exec, browser });
const WEB = 'https://web.whatsapp.com/';

describe('pcAppFor', () => {
  it('prefers an installed app, then the web page', () => {
    expect(pcAppFor('WhatsApp', [app('astra-app-1', 'WhatsApp Web')])).toEqual({ id: 'astra-app-1' });
    expect(pcAppFor('WhatsApp Business', [app('x', 'Whats')])).toEqual({ url: WEB });
  });
  it('leaves other phone apps alone, also when the PC has one of that name', () => {
    expect(pcAppFor('Settings', [app('gnome-settings', 'Settings')])).toBeNull();
    expect(pcAppFor('constructor', [])).toBeNull();
  });
  it('uses the chosen browser: its own shortcut, else a page', () => {
    const apps = [
      app('chrome-abc-Default', 'WhatsApp Web', '/usr/bin/astra-browser --app-id=abc'),
      app('astra-browser', 'Astra Browser', '/usr/bin/astra-browser %u', true),
      app('brave_brave', 'Brave', 'env BAMF=1 /snap/bin/brave %U', true),
      app('org.mozilla.firefox', 'Firefox', '/usr/bin/flatpak run --branch=stable --command=firefox org.mozilla.firefox @@u %u @@', true),
      app('com.ktechpit.whatsie', 'WhatsApp', '/usr/bin/flatpak run --branch=stable com.ktechpit.whatsie'),
    ];
    expect(pcAppFor('WhatsApp Business', apps, { whatsapp: 'astra-browser', messenger: 'brave_brave' })).toEqual({ id: 'chrome-abc-Default' });
    expect(pcAppFor('WhatsApp', apps, { whatsapp: 'brave_brave' })).toEqual({ id: 'brave_brave', url: WEB });
    expect(pcAppFor('WhatsApp', apps, { whatsapp: 'org.mozilla.firefox' })).toEqual({ id: 'org.mozilla.firefox', url: WEB });
    expect(pcAppFor('WhatsApp', apps, { whatsapp: 'gone' })).toEqual({ id: 'chrome-abc-Default' });
    expect(pcAppFor('WhatsApp', apps, { whatsapp: 'com.ktechpit.whatsie' })).toEqual({ id: 'chrome-abc-Default' });
    expect(pcAppFor('Messenger', apps, { whatsapp: 'astra-browser', messenger: 'brave_brave' })).toEqual({ id: 'brave_brave', url: 'https://www.messenger.com/' });
  });
  it('knows an app by its package name, which older phones send', () => {
    const apps = [app('chrome-abc-Default', 'WhatsApp Web', '/usr/bin/astra-browser --app-id=abc')];
    expect(pcAppFor('com.whatsapp.w4b', apps)).toEqual({ id: 'chrome-abc-Default' });
    expect(pcAppFor('com.whatsapp', apps)).toEqual({ id: 'chrome-abc-Default' });
    expect(pcAppFor('com.facebook.orca', apps)).toEqual({ url: 'https://www.messenger.com/' });
    expect(pcAppFor('com.android.settings', apps)).toBeNull();
  });
  it('reads the names as phones send them: a no-break space, invisible marks', () => {
    expect(pcAppFor('WhatsApp\u00a0Business', [])).toEqual({ url: WEB });
    expect(pcAppFor('\u200eWhatsApp', [])).toEqual({ url: WEB });
  });
  it('offers the browsers and says which apps the PC has', () => {
    const v = phoneAppsView([app('org.telegram.desktop', 'Telegram Desktop'), app('firefox', 'Firefox', 'firefox', true)]);
    expect(v.browsers).toEqual([{ id: 'firefox', name: 'Firefox' }]);
    expect(v.apps.find((a) => a.key === 'telegram')?.installed).toBe('Telegram Desktop');
    expect(v.apps.find((a) => a.key === 'messenger')?.installed).toBeUndefined();
  });
});
