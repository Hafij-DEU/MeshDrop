// Every page of the app in one place: its name, the line under its title, its icon and its two colours
// (the coloured square in the sidebar and the picture on the page). The sidebar, the phone's More
// page, the search box and the page heads all read from here.
import { mark } from './i18n.ts';

export type PageId =
  | 'Home'
  | 'Send'
  | 'Received'
  | 'Messages'
  | 'Calls'
  | 'Remote'
  | 'Keyboard and mouse'
  | 'Webcam'
  | 'Sound'
  | 'Android Desk'
  | 'Phone mirror'
  | 'Extendo'
  | 'With PC'
  | 'Continue'
  | 'Watch party'
  | 'Share to Xiaomi'
  | 'Device files'
  | 'Google Drive'
  | 'Sync'
  | 'Guests'
  | 'Connection'
  | 'Devices'
  | 'Phone sign-in'
  | 'Mesh'
  | 'Transfers'
  | 'General'
  | 'Appearance'
  | 'Files'
  | 'Clipboard'
  | 'Notifications'
  | 'Network'
  | 'No Wi-Fi'
  | 'About';

export interface PageInfo {
  id: PageId;
  /** Shown name (translated with t()). */
  name: string;
  /** One line under the title, and the text next to the picture. */
  hint: string;
  icon: string;
  /** The square's gradient, from → to. */
  colors: [string, string];
  group: 'main' | 'phone' | 'across' | 'share' | 'devices' | 'settings' | 'end';
}

export const GROUP_NAME: Record<PageInfo['group'], string> = {
  main: '',
  phone: mark('Your phone on this PC'),
  across: mark('Work across devices'),
  share: mark('Share'),
  devices: mark('Your devices'),
  settings: mark('Settings'),
  end: '',
};

export const PAGES: PageInfo[] = [
  { id: 'Home', name: mark('Home'), hint: '', icon: 'M3 11l9-7 9 7M5 10v10h5v-6h4v6h5V10', colors: ['#6366f1', '#a855f7'], group: 'main' },
  { id: 'Send', name: mark('Send'), hint: mark('Files, folders, text'), icon: 'M4 12l16-8-6 16-2-7-8-1z', colors: ['#3b82f6', '#6366f1'], group: 'main' },
  { id: 'Received', name: mark('Received'), hint: mark('Your inbox'), icon: 'M12 4v11M7 10l5 5 5-5M5 20h14', colors: ['#06b6d4', '#3b82f6'], group: 'main' },
  { id: 'Messages', name: mark('Phone messages'), hint: mark('Read and send SMS and reply to phone chats from this PC'), icon: 'M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z', colors: ['#3b82f6', '#0ea5e9'], group: 'phone' },
  { id: 'Calls', name: mark('Phone calls'), hint: mark('Dial, answer and see recent calls of your phones from this PC'), icon: 'M22 16.92v3a2 2 0 0 1-2.18 2 19.79 19.79 0 0 1-8.63-3.07 19.5 19.5 0 0 1-6-6 19.79 19.79 0 0 1-3.07-8.67A2 2 0 0 1 4.11 2h3a2 2 0 0 1 2 1.72c.127.96.361 1.903.7 2.81a2 2 0 0 1-.45 2.11L8.09 9.91a16 16 0 0 0 6 6l1.27-1.27a2 2 0 0 1 2.11-.45c.907.339 1.85.573 2.81.7A2 2 0 0 1 22 16.92z', colors: ['#22c55e', '#10b981'], group: 'phone' },
  { id: 'Android Desk', name: mark('Phone apps'), hint: mark('Run phone apps in their own windows on this PC'), icon: 'M2 4h20v13H2zM8 21h8M12 17v4M14 7h4v7h-4z', colors: ['#22c55e', '#14b8a6'], group: 'phone' },
  { id: 'Phone mirror', name: mark('Phone screen mirroring'), hint: mark('Mirror your phone screen on this PC with all mirror settings and phone keys'), icon: 'M7 2h10v20H7zM11 18h2', colors: ['#3b82f6', '#6366f1'], group: 'phone' },
  { id: 'Webcam', name: mark('Phone as webcam'), hint: mark("Use a phone's camera and microphone on the PC, for video calls"), icon: 'M23 7l-7 5 7 5V7zM1 5h15v14H1z', colors: ['#ec4899', '#f43f5e'], group: 'phone' },
  { id: 'With PC', name: mark('With your PC'), hint: mark('Second screen, this phone on the PC, the PC mouse and keyboard, camera and sound'), icon: 'M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01', colors: ['#84cc16', '#14b8a6'], group: 'phone' },
  { id: 'Keyboard and mouse', name: mark('Shared mouse & keyboard'), hint: mark("Move this PC's mouse and keyboard on to your phones, like one big desk"), icon: 'M3 6h12v8H3zM6 10h6M17 8a3 3 0 0 1 6 0v7a3 3 0 0 1-6 0zM20 8v3', colors: ['#8b5cf6', '#6366f1'], group: 'across' },
  { id: 'Extendo', name: mark('Second screen'), hint: mark('Use your phone or tablet as a second monitor for this PC'), icon: 'M3 5h12v9H3zM17 8h4v11h-9v-3', colors: ['#84cc16', '#22c55e'], group: 'across' },
  { id: 'Remote', name: mark('Remote control & find'), hint: mark('Touchpad, keyboard, slides and media for your PC; find a device; notifications'), icon: 'M7 3h10v18H7zM12 17h.01M10 7h4M9 11h6', colors: ['#f43f5e', '#f97316'], group: 'across' },
  { id: 'Sound', name: mark('Sound between devices'), hint: mark("Play this PC's sound on a phone, or a phone's sound on the PC"), icon: 'M11 5 6 9H2v6h4l5 4V5zM15.5 8.5a5 5 0 0 1 0 7M19 5a10 10 0 0 1 0 14', colors: ['#f59e0b', '#ef4444'], group: 'across' },
  { id: 'Continue', name: mark('Continue on another device'), hint: mark('Carry on with a page on another device, at the same spot'), icon: 'M4 6h10v12H4zM17 9h3v9h-6M14 12h6M17 9l3 3-3 3', colors: ['#0ea5e9', '#8b5cf6'], group: 'across' },
  { id: 'Device files', name: mark('Device files'), hint: mark("Open your phone's or PC's files and copy both ways, no code needed"), icon: 'M3 6h6l2 2h10v11H3zM12 11v5M9.5 13.5 12 16l2.5-2.5', colors: ['#0ea5e9', '#22c55e'], group: 'share' },
  { id: 'Google Drive', name: mark('Google Drive'), hint: mark('Parallel upload, live sync, reboot auto-resume & Reefora Files mount'), icon: 'M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z', colors: ['#3b82f6', '#10b981'], group: 'share' },
  { id: 'Sync', name: mark('Folder sync & photo backup'), hint: mark('Keep one folder the same on your devices; phone photo backup'), icon: 'M4 12a8 8 0 0 1 14-5.3M20 4v4h-4M20 12a8 8 0 0 1-14 5.3M4 20v-4h4', colors: ['#22c55e', '#84cc16'], group: 'share' },
  { id: 'Guests', name: mark('Share with a browser'), hint: mark('Let someone without the app send or get files from a browser'), icon: 'M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8zM4 21a8 8 0 0 1 16 0', colors: ['#f97316', '#ec4899'], group: 'share' },
  { id: 'Watch party', name: mark('Watch together'), hint: mark('Watch YouTube or any video together, in step: share a 6-character code'), icon: 'M3 5h18v12H3zM8 21h8M10 9l5 3-5 3z', colors: ['#e11d48', '#a855f7'], group: 'share' },
  { id: 'Share to Xiaomi', name: mark('Xiaomi ShareMe'), hint: mark('Send to and receive from Xiaomi phones (ShareMe)'), icon: 'M4 8h14M14 4l4 4-4 4M20 16H6M10 12l-4 4 4 4', colors: ['#f97316', '#f59e0b'], group: 'share' },
  { id: 'Connection', name: mark('Add a device'), hint: mark('Add a phone or tablet: as a web page, with the app, or into your mesh'), icon: 'M3 3h7v7H3zM14 3h7v7h-7zM3 14h7v7H3zM14 14h3v3h-3zM18 18h3v3h-3z', colors: ['#8b5cf6', '#ec4899'], group: 'devices' },
  { id: 'Devices', name: mark('Devices & Mesh'), hint: mark('Paired devices, mesh hub, internet access and USB phone setup'), icon: 'M4 5h10v14H4zM16 9h4v10h-4M8 16h2', colors: ['#3b82f6', '#06b6d4'], group: 'devices' },
  { id: 'Phone sign-in', name: mark('Phone sign-in'), hint: mark('Use your phone to approve Ubuntu sign-in after boot'), icon: 'M6 11h12v10H6zM9 11V7a3 3 0 0 1 6 0v4M12 15v2', colors: ['#2563eb', '#14b8a6'], group: 'devices' },
  { id: 'Transfers', name: mark('Transfer history'), hint: mark('Unfinished sends and transfer history'), icon: 'M7 4v14M3 14l4 4 4-4M17 20V6M13 10l4-4 4 4', colors: ['#10b981', '#06b6d4'], group: 'devices' },

  { id: 'General', name: mark('General'), hint: mark('Permissions, device name, start-up and shortcuts'), icon: 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM12 2v3M12 19v3M4.2 4.2l2.1 2.1M17.7 17.7l2.1 2.1M2 12h3M19 12h3M4.2 19.8l2.1-2.1M17.7 6.3l2.1-2.1', colors: ['#64748b', '#94a3b8'], group: 'settings' },
  { id: 'Appearance', name: mark('Appearance'), hint: mark('Language, light or dark, and the colours of the app'), icon: 'M12 3a9 9 0 1 0 0 18c1 0 1.5-.8 1.5-1.6 0-1-.8-1.4-.8-2.3 0-1 .8-1.6 1.8-1.6H17a4 4 0 0 0 4-4c0-4.7-4-8.5-9-8.5zM7.5 11h.01M10 7h.01M15 7.5h.01', colors: ['#8b5cf6', '#d946ef'], group: 'settings' },
  { id: 'Files', name: mark('Received files'), hint: mark('Where received files go, how they are sorted and when they are cleaned up'), icon: 'M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2zM12 10v6M9 13l3 3 3-3', colors: ['#0ea5e9', '#22d3ee'], group: 'settings' },
  { id: 'Clipboard', name: mark('Clipboard'), hint: mark('Copy on one device, paste on the other'), icon: 'M9 4h6v3H9zM7 6H5v14h14V6h-2M9 12h6M9 16h4', colors: ['#14b8a6', '#06b6d4'], group: 'settings' },
  { id: 'Notifications', name: mark('Notifications'), hint: mark('What Reefora Drop tells you, and what your phone shows here'), icon: 'M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.94 1.94 0 0 0 3.4 0', colors: ['#ef4444', '#f97316'], group: 'settings' },
  { id: 'Network', name: mark('Network'), hint: mark('How your devices find each other, guest links and add-ons'), icon: 'M2 9a15 15 0 0 1 20 0M5 12.5a10 10 0 0 1 14 0M8.5 16a5 5 0 0 1 7 0M12 19.5h.01', colors: ['#2563eb', '#38bdf8'], group: 'settings' },
  { id: 'No Wi-Fi', name: mark('No Wi-Fi'), hint: mark('Bluetooth and hotspots, for when there is no shared network'), icon: 'M7 7l10 10-5 4V3l5 4L7 17', colors: ['#4f46e5', '#0ea5e9'], group: 'settings' },
  { id: 'About', name: mark('About'), hint: mark('Version, licence, source code'), icon: 'M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18zM12 11v5M12 8h.01', colors: ['#64748b', '#475569'], group: 'end' },
];

export const PAGE: Record<PageId, PageInfo> = Object.fromEntries(PAGES.map((p) => [p.id, p])) as Record<PageId, PageInfo>;

/**
 * What the search box finds: settings rows (with the page they are on; the row glows when picked) and
 * things inside the feature pages (the page opens). Each has a few everyday words people may type
 * instead of the label ("dark mode", "startup", "download folder"…), matched in English too.
 */
export const FINDABLE: [PageId, string, string][] = [
  ['General', mark('Permissions'), 'allow access battery background permission accessibility overlay'],
  ['General', mark('Device name'), 'rename computer phone name alias'],
  ['General', mark('Port'), 'tcp firewall number'],
  ['General', mark('Start Reefora Drop when I log in'), 'startup boot autostart login launch'],
  ['General', mark('Start in the tray (no window)'), 'startup hidden minimized tray background'],
  ['General', mark('Keep running in the tray when the window is closed'), 'close minimize tray background quit'],
  ['General', mark('Keyboard shortcut'), 'hotkey keybinding ctrl alt clipboard'],
  ['General', mark('Devices that may control this PC'), 'remote control touchpad keyboard allow phone'],
  ['General', mark('Open links my devices send with "Open on device"'), 'links browser url open'],
  ['General', mark('Count this device'), 'statistics users privacy telemetry anonymous'],
  ['General', mark('Open config folder'), 'keys configuration files data'],
  ['General', mark('Show the setup again'), 'first start wizard welcome permissions'],
  ['Appearance', mark('Language'), 'translate english turkish bangla'],
  ['Appearance', mark('Theme'), 'dark mode light mode night black midnight'],
  ['Appearance', mark('Colours'), 'color palette accent gradient look'],
  ['Appearance', mark('Feature pictures'), 'images illustrations intro dismiss'],
  ['Files', mark('Save received files in'), 'download folder location inbox directory path'],
  ['Files', mark('Delete received files after'), 'clean up cleanup storage space old'],
  ['Files', mark('Smart inbox: put received files in Images, Videos, Audio, Documents, Archives or Other'), 'sort organize folders types'],
  ['Files', mark('Read receipts: tell the sender when I open what it sent'), 'seen opened receipt'],
  ['Files', mark('Print files my devices send with "Print on PC"'), 'printer print'],
  ['Clipboard', mark('Shared clipboard: text I copy goes to my online devices'), 'copy paste sync universal clipboard'],
  ['Clipboard', mark('Put received clipboard text on my clipboard'), 'copy paste receive'],
  ['Notifications', mark('Show notifications'), 'alerts popups sound mute silence'],
  ['Notifications', mark('Show notifications from my phones'), 'phone notifications mirror alerts sms'],
  ['Notifications', mark('Open phone apps in'), 'browser whatsapp telegram messenger instagram discord click'],
  ['Notifications', mark('Notifications from your phone'), 'mirror phone alerts messages'],
  ['Network', mark('Find devices on this network automatically'), 'discovery scan lan wifi nearby auto'],
  ['Network', mark('A guest link works for'), 'guest expiry time minutes hours'],
  ['Network', mark('Share to Xiaomi'), 'shareme mi xiaomi redmi poco add-on'],
  ['No Wi-Fi', mark('Use Bluetooth when there is no shared network'), 'bluetooth offline no internet'],
  ['No Wi-Fi', mark('Everything over Bluetooth (even on the same network)'), 'bluetooth only always'],
  ['No Wi-Fi', mark("When Reefora Drop joins a phone's hotspot, never use the phone's mobile data"), 'tether mobile data hotspot'],
  ['No Wi-Fi', mark('Sound over Bluetooth'), 'audio quality bitrate kbit'],
  ['No Wi-Fi', mark('Hotspot'), 'tethering access point wifi direct'],
  ['About', mark('What’s new'), "what's new changelog version release notes update"],
  ['About', mark('Licence'), 'license gpl open source'],
  ['About', mark('Source code'), 'github repository'],
  ['About', mark('Privacy'), 'policy data'],
];

/** Things on the feature pages the search box also finds (picking one opens the page). */
export const FEATURE_FIND: [PageId, string, string][] = [
  ['General', mark('Keep Reefora Drop alive'), 'battery background killed stops sleep xiaomi autostart'],
  ['Keyboard and mouse', mark('Keyboard and mouse'), 'kvm share mouse keyboard cursor edge synergy control phone switch shortcut hotkey super z ctrl shift push past the edge'],
  ['Webcam', mark('Microphone'), 'mic camera video call zoom meet teams back camera front camera'],
  ['Sound', mark('Bluetooth audio'), 'speaker music audio earbuds a2dp volume'],
  ['Remote', mark('Find My Device'), 'ring lost phone locate'],
  ['Remote', mark('Touchpad'), 'trackpad mouse remote control'],
  ['Android Desk', mark('Phone as a desktop'), 'android desk dex big screen phone apps windows scrcpy'],
  ['Extendo', mark('Second screen'), 'extendo second monitor display tablet extend'],
  ['Device files', mark('Browse phone files'), 'files file manager browse folders storage harbor copy phone pc explorer'],
  ['Sync', mark('Photo backup'), 'camera gallery pictures backup'],
  ['Guests', mark('Show a guest QR code'), 'guest browser visitor friend share qr'],
  ['Devices', mark('Internet access'), 'remote anywhere tailscale cloudflare tunnel internet relay'],
  ['Devices', mark('Invite QR code'), 'join add devices pair qr'],
  ['Devices', mark('Set up a phone (USB)'), 'adb usb cable phone setup pair'],
  ['Continue', mark('Set up the browser extension'), 'chrome firefox browser handoff tab'],
];
