import { describe, expect, it } from 'vitest';
import { pcAppFor } from '../src/main/phone-app.ts';

describe('pcAppFor', () => {
  it('prefers an installed app, then the web page', () => {
    expect(pcAppFor('WhatsApp', [{ id: 'astra-app-1', name: 'WhatsApp Web' }])).toEqual({ id: 'astra-app-1' });
    expect(pcAppFor('WhatsApp Business', [{ id: 'x', name: 'Whats' }])).toEqual({ url: 'https://web.whatsapp.com/' });
  });
  it('leaves other phone apps alone, also when the PC has one of that name', () => {
    expect(pcAppFor('Settings', [{ id: 'gnome-settings', name: 'Settings' }])).toBeNull();
    expect(pcAppFor('constructor', [])).toBeNull();
  });
});
