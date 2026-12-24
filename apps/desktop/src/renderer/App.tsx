import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { BgArt } from './components/BgArt.tsx';
import type { AppState, EngineStatusView, GDriveStateView } from '../shared/api.ts';
import { NewStamp, PageChanges, PageStamp, ReleaseNotesAfterUpdate } from './components/ReleaseNotes.tsx';
import { Toasts, type ToastItem } from './components/Toast.tsx';
import { errorText, fmtBytes } from './format.ts';
import { mark, t } from './i18n.ts';
import { GuestOffer } from './components/GuestOffer.tsx';
import { QuickPrefs } from './components/QuickPrefs.tsx';
import { Glyph, GoogleDriveLogo, Intro, PageHead, PageIcon, Row, Group, Switch, useSettings } from './components/Kit.tsx';
import { Search } from './components/Search.tsx';
import { SETTINGS_IDS, SettingsWindow } from './components/SettingsWindow.tsx';
import { SETUP_EVENT, Setup, permissionsMissing, setupPending } from './components/Permissions.tsx';
import { GROUP_NAME, PAGE, PAGES, type PageId, type PageInfo } from './registry.ts';
import { Devices } from './pages/Devices.tsx';
import { PhoneSignIn } from './pages/PhoneSignIn.tsx';
import { Connection } from './pages/Connection.tsx';
import { Guests } from './pages/Guests.tsx';
import { Home } from './pages/Home.tsx';
import { Inbox } from './pages/Inbox.tsx';
import { Mesh } from './pages/Mesh.tsx';
import { PairedDevices } from './pages/PairedDevices.tsx';
import { DeviceControlView } from './components/DeviceDeck.tsx';
import { DeviceApps } from './components/AndroidDesk.tsx';
import { Calls } from './pages/Calls.tsx';
import { Messages } from './pages/Messages.tsx';
import { AndroidDeskPage, ExtendoPage, KvmPage, Remote, SoundPage, WebcamPage } from './pages/Remote.tsx';
import { WatchParty } from './pages/WatchParty.tsx';
import { Handoff } from './pages/Handoff.tsx';
import { About, AppearancePage, ClipboardPage, FilesPage, GeneralPage, MAIN_SWITCH, NetworkPage, NoWifiPage, NotificationsPage } from './pages/Settings.tsx';
import { Sync } from './pages/Sync.tsx';
import { GoogleDrive, summarizeDrive, type DriveSubTab } from './pages/GoogleDrive.tsx';
import { Transfers } from './pages/Transfers.tsx';
import { QrShare } from './pages/QrShare.tsx';
import { WithPc } from './pages/WithPc.tsx';
import { DeviceFiles } from './pages/DeviceFiles.tsx';

/** Home, Send, Received are tabs; every other page is a "sub" page (under More on a phone). */
type Tab = 'Home' | 'Send' | 'Received' | 'More';
type Sub = Exclude<PageId, 'Home' | 'Send' | 'Received'>;

const WIDE = matchMedia('(min-width: 860px)');
/** True while the window is wide enough for the sidebar layout (PC); false on phones. */
function useWide(): boolean {
  const [wide, setWide] = useState(WIDE.matches);
  useEffect(() => {
    const on = () => setWide(WIDE.matches);
    WIDE.addEventListener('change', on);
    return () => WIDE.removeEventListener('change', on);
  }, []);
  return wide;
}

/** How often each page was opened on this device (Home's "Most used" row); kept in this device's storage only. */
const USAGE_KEY = 'md.usage';
function readUsage(): Record<string, number> {
  try {
    const j = JSON.parse(localStorage.getItem(USAGE_KEY) ?? '{}') as unknown;
    return j && typeof j === 'object' ? (j as Record<string, number>) : {};
  } catch {
    return {};
  }
}
function countUse(page: string): Record<string, number> {
  const u = readUsage();
  u[page] = (u[page] ?? 0) + 1;
  try {
    localStorage.setItem(USAGE_KEY, JSON.stringify(u));
  } catch {
    /* private mode: the row just stays empty */
  }
  return u;
}

/** Runs an action; shows its error (or `ok`, or a string it returns) as a toast. Resolves undefined on error. */
export type Run = <T>(fn: () => Promise<T>, ok?: string) => Promise<T | undefined>;

/** Scrolls to the row or group the search picked and makes it glow for a moment. */
function flash(key: string): void {
  let tries = 0;
  const go = () => {
    const el = document.querySelector<HTMLElement>(`[data-find="${CSS.escape(key)}"]`);
    if (!el) {
      if (tries++ < 10) setTimeout(go, 60);
      return;
    }
    el.scrollIntoView({ behavior: 'smooth', block: 'center' });
    el.classList.remove('flash');
    void el.offsetWidth;
    el.classList.add('flash');
  };
  setTimeout(go, 30);
}

/** Pages whose head switch used to show only "a session is running": the switch now turns the whole page off. */
const SESSION_PAGES = ['Android Desk', 'Phone mirror', 'Extendo', 'Sound', 'Webcam'];
const PAGES_OFF_KEY = 'md.pagesOff';
const readPagesOff = (): string[] => {
  try {
    const v = JSON.parse(localStorage.getItem(PAGES_OFF_KEY) ?? '[]') as unknown;
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  } catch {
    return [];
  }
};

/** A page body that is locked (inert, dimmed) while its page is switched off. */
function OffBody({ off, children }: { off: boolean; children: ReactNode }) {
  if (!off) return <>{children}</>;
  return (
    <>
      <p className="page-off-note">{t('This page is off. Turn it on with the switch at the top.')}</p>
      <div className="page-off" inert>
        {children}
      </div>
    </>
  );
}

const SETTINGS_TABS: { id: Sub; label: string }[] = [
  { id: 'General', label: mark('General') },
  { id: 'Appearance', label: mark('Appearance') },
  { id: 'Files', label: mark('Received files') },
  { id: 'Clipboard', label: mark('Clipboard') },
  { id: 'Notifications', label: mark('Notifications') },
  { id: 'Network', label: mark('Network') },
  { id: 'No Wi-Fi', label: mark('No Wi-Fi') },
];
const SETTINGS_TAB_IDS = new Set<Sub>(SETTINGS_TABS.map((x) => x.id));

/** The body of one settings section (a page on a phone, the right side of the settings window on a PC). */
function SettingsSection({ sub, state, run, go }: { sub: Sub; state: AppState; run: Run; go: (s: Sub) => void }) {
  const [value, set] = useSettings(state, run);
  return sub === 'About' ? (
    <About />
  ) : sub === 'General' ? (
    <GeneralPage state={state} run={run} />
  ) : sub === 'Appearance' ? (
    <AppearancePage />
  ) : sub === 'Files' ? (
    <FilesPage state={state} run={run} />
  ) : sub === 'Clipboard' ? (
    <ClipboardPage value={value} set={set} />
  ) : sub === 'Notifications' ? (
    <NotificationsPage state={state} value={value} set={set} go={go} />
  ) : sub === 'Network' ? (
    <NetworkPage state={state} run={run} value={value} set={set} />
  ) : (
    <NoWifiPage state={state} run={run} value={value} set={set} />
  );
}

/** One sub page: its head (with the central on/off switch), picture and body. */
function SubPage({
  sub,
  state,
  run,
  back,
  onBack,
  go,
  driveTabReq,
}: {
  sub: Sub;
  state: AppState;
  run: Run;
  back?: string;
  onBack?: () => void;
  go: (s: Sub) => void;
  driveTabReq?: { tab: DriveSubTab; seq: number };
}) {
  const [value, set] = useSettings(state, run);
  const [engines, setEngines] = useState<EngineStatusView>({
    androidDesk: false,
    deskCount: 0,
    extendo: false,
    secondScreen: { running: false },
    windows: [],
  });
  const pollEngines = useCallback(() => {
    void window.meshdrop.engineStatus?.().then(setEngines, () => undefined);
  }, []);
  useEffect(() => {
    if ((sub !== 'Android Desk' && sub !== 'Phone mirror' && sub !== 'Extendo') || !window.meshdrop.engineStatus) return;
    pollEngines();
    const id = setInterval(pollEngines, 1500);
    return () => clearInterval(id);
  }, [sub, pollEngines]);
  useEffect(() => {
    const feature = sub === 'Android Desk' ? 'desk' : sub === 'Keyboard and mouse' ? 'keyboard' : undefined;
    if (feature) void window.meshdrop.requestDebuggingFeature?.(feature).catch(() => undefined);
  }, [sub]);
  const [pagesOff, setPagesOff] = useState(readPagesOff);
  const main = MAIN_SWITCH[sub];
  const android = state.platform === 'android';
  const phones = state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'hub' && d.deviceType !== 'desktop' && d.deviceType !== 'headless');
  const onlinePhone = phones.find((d) => d.reach !== 'offline') ?? phones[0];

  let toggle:
    | {
        checked: boolean;
        onChange: (on: boolean) => void;
        label: string;
        disabled?: boolean;
      }
    | undefined;
  if (main) {
    toggle = {
      checked: value[main[0]] as boolean,
      onChange: (on) => set({ [main[0]]: on }),
      label: main[1],
    };
  } else if (!android && sub === 'Keyboard and mouse' && value.kvm) {
    const kvm = value.kvm;
    toggle = {
      checked: kvm.on,
      onChange: (on) => set({ kvm: { ...kvm, on } }),
      label: mark('Keyboard and mouse'),
    };
  } else if (!android && sub === 'Webcam') {
    const cam = value.webcam ?? {
      on: false,
      camera: 'back' as const,
      mirror: false,
      rotate: 0 as const,
    };
    const deviceId = phones.some((p) => p.deviceId === cam.deviceId) ? cam.deviceId : onlinePhone?.deviceId;
    toggle = {
      checked: cam.on,
      disabled: !cam.on && !deviceId,
      onChange: (on) => {
        set({ webcam: { ...cam, on, ...(deviceId ? { deviceId } : {}) } });
        // Off also stops a camera stream started from a device tile.
        if (!on) for (const st of state.streams ?? []) if (st.kind === 'camera') void run(() => window.meshdrop.streamStop(st.id));
      },
      label: mark('Webcam'),
    };
  } else if (!android && sub === 'Remote') {
    toggle = {
      checked: value.phoneNotifications,
      onChange: (on) => set({ phoneNotifications: on }),
      label: mark('Remote'),
    };
  } else if (!android && sub === 'Continue') {
    toggle = {
      checked: value.openLinks,
      onChange: (on) => set({ openLinks: on }),
      label: mark('Continue'),
    };
  } else if (!android && sub === 'Sound') {
    const active = (state.streams ?? []).filter((s) => s.kind === 'sound' || s.kind === 'sound-out' || s.kind === 'audio' || s.kind === 'bt-audio');
    const on = active.length > 0;
    const readyPhone = phones.find((p) => p.reach !== 'offline');
    toggle = {
      checked: on,
      disabled: !on && (!readyPhone || !window.meshdrop.streamStart),
      onChange: (want) =>
        void run(async () => {
          if (!want) {
            for (const st of active) await window.meshdrop.streamStop(st.id);
          } else if (readyPhone && window.meshdrop.streamStart) {
            await window.meshdrop.streamStart(readyPhone.deviceId, 'sound');
          }
        }),
      label: mark('Sound'),
    };
  } else if (!android && sub === 'Android Desk' && window.meshdrop.deskLaunch) {
    const firstAdb = (state.kvm?.adb ?? []).find((d) => d.state === 'device')?.serial;
    toggle = {
      checked: engines.androidDesk,
      disabled: !engines.androidDesk && !firstAdb,
      onChange: (want) =>
        void run(async () => {
          if (want && firstAdb)
            await window.meshdrop.deskLaunch!({
              serial: firstAdb,
              mode: 'desktop',
              resolution: '1920x1080',
              fps: 60,
              bitrate: 16,
              audio: true,
              stayAwake: true,
            });
          else await window.meshdrop.deskStopAll?.();
          pollEngines();
        }),
      label: mark('Android Desk & Mirroring'),
    };
  } else if (!android && sub === 'Extendo' && window.meshdrop.extendoStart) {
    toggle = {
      checked: engines.extendo,
      onChange: (want) =>
        void run(async () => {
          if (want)
            await window.meshdrop.extendoStart!({
              mode: 'extend',
              fps: 60,
              bitrate: 16,
              scale: 1,
              usb: true,
              wifi: true,
            });
          else await window.meshdrop.extendoStop?.();
          pollEngines();
        }),
      label: mark('Second screen'),
    };
  }

  let pageOff = false;
  if (!android && toggle && SESSION_PAGES.includes(sub)) {
    // Off = the page is off (saved on this PC) and any running session stops; On = the page can be used.
    const stop = toggle.onChange;
    pageOff = pagesOff.includes(sub);
    toggle = {
      checked: !pageOff,
      label: toggle.label,
      onChange: (on) => {
        const next = on ? pagesOff.filter((p) => p !== sub) : [...new Set([...pagesOff, sub])];
        localStorage.setItem(PAGES_OFF_KEY, JSON.stringify(next));
        setPagesOff(next);
        if (!on) stop(false); // stops whatever runs (no-op when idle)
      },
    };
  }

  const pageHint = !android && sub === 'Remote' ? mark('Find a device and view or reply to notifications from your phones') : undefined;
  const inSettingsHub = SETTINGS_TAB_IDS.has(sub);

  return (
    <div className={`subpage page-${sub.replace(/ /g, '-')}`}>
      <PageHead
        id={inSettingsHub ? 'General' : sub}
        title={inSettingsHub ? mark('Settings') : undefined}
        hint={inSettingsHub ? mark('General, appearance, received files, clipboard, notifications, network and no Wi-Fi') : pageHint}
        back={back}
        onBack={onBack}
        toggle={toggle}
        extra={<>
          {sub === 'Phone sign-in' ? <NewStamp feature="phoneSignIn" /> : sub === 'Android Desk' ? <NewStamp feature="androidDesk" /> : sub === 'With PC' ? <NewStamp feature="withPc" /> : null}
          <PageStamp page={sub} />
        </>}
      />
      <PageChanges page={sub} />
      {inSettingsHub && (
        <div className="settings-hub-tabs" role="tablist" aria-label={t('Settings')}>
          {SETTINGS_TABS.map((tabItem) => (
            <button
              key={tabItem.id}
              type="button"
              role="tab"
              aria-selected={sub === tabItem.id}
              className={`settings-hub-tab${sub === tabItem.id ? ' active' : ''}`}
              onClick={() => go(tabItem.id)}
            >
              {t(tabItem.label)}
            </button>
          ))}
        </div>
      )}
      {!inSettingsHub && sub !== 'Google Drive' && <Intro id={sub} hint={pageHint} />}
      {sub === 'Phone sign-in' ? (
        <PhoneSignIn run={run} />
      ) : sub === 'Messages' ? (
        <Messages state={state} run={run} />
      ) : sub === 'Calls' ? (
        <Calls state={state} run={run} />
      ) : sub === 'Remote' ? (
        <Remote state={state} run={run} noteSettings={() => go('Notifications')} />
      ) : sub === 'Keyboard and mouse' ? (
        <KvmPage state={state} run={run} />
      ) : sub === 'Android Desk' ? (
        <OffBody off={pageOff}>
          {/Linux/.test(navigator.userAgent) && !android && (
            <Group>
              <Row label="Phone music in Fusion Desk" hint="Show the active track and playback controls in the taskbar when the phone is connected over authorized USB or Wi-Fi debugging." asLabel>
                <Switch label="Phone music in Fusion Desk" checked={value.phoneMusic !== false} onChange={(phoneMusic) => set({ phoneMusic })} />
              </Row>
            </Group>
          )}
          <AndroidDeskPage state={state} run={run} windows={engines.windows ?? []} onRefreshStatus={pollEngines} onSetup={() => go('Keyboard and mouse')} />
        </OffBody>
      ) : sub === 'Phone mirror' ? (
        <OffBody off={pageOff}>
          <ExtendoPage state={state} run={run} status={engines.secondScreen} onChange={pollEngines} section="mirror" />
        </OffBody>
      ) : sub === 'Extendo' ? (
        <OffBody off={pageOff}>
          <ExtendoPage state={state} run={run} status={engines.secondScreen} onChange={pollEngines} section="second-screen" />
        </OffBody>
      ) : sub === 'Webcam' ? (
        <OffBody off={pageOff}>
          <WebcamPage state={state} run={run} />
        </OffBody>
      ) : sub === 'Sound' ? (
        <OffBody off={pageOff}>
          <SoundPage state={state} run={run} />
        </OffBody>
      ) : sub === 'Continue' ? (
        <Handoff state={state} run={run} />
      ) : sub === 'Watch party' ? (
        <WatchParty state={state} run={run} />
      ) : sub === 'Share to Xiaomi' ? (
        <QrShare state={state} run={run} />
      ) : sub === 'With PC' ? (
        <WithPc state={state} run={run} onOpen={(p) => go(p)} />
      ) : sub === 'Connection' ? (
        <Connection state={state} run={run} onOpen={(p) => go(p)} />
      ) : sub === 'Devices' ? (
        <PairedDevices state={state} run={run} />
      ) : sub === 'Device files' ? (
        <DeviceFiles state={state} run={run} />
      ) : sub === 'Google Drive' ? (
        <GoogleDrive run={run} initialTab={driveTabReq} />
      ) : sub === 'Sync' ? (
        <Sync state={state} run={run} />
      ) : sub === 'Guests' ? (
        <Guests state={state} run={run} />
      ) : sub === 'Mesh' ? (
        <Mesh state={state} run={run} />
      ) : sub === 'Transfers' ? (
        <Transfers state={state} run={run} />
      ) : (
        <SettingsSection sub={sub} state={state} run={run} go={go} />
      )}
    </div>
  );
}

export function App() {
  const wideWindow = useWide();
  const [tab, setTab] = useState<Tab>('Home');
  const [sub, setSub] = useState<Sub | null>(null);
  // Where a page's back step goes: Home when it was opened from Home, else the More list.
  const [backTo, setBackTo] = useState<'Home' | 'More'>('More');
  const [usage, setUsage] = useState(readUsage);
  const [setup, setSetup] = useState(setupPending);
  const [onboardingConnect, setOnboardingConnect] = useState(false);
  useEffect(() => {
    const on = () => setSetup(true);
    window.addEventListener(SETUP_EVENT, on);
    return () => window.removeEventListener(SETUP_EVENT, on);
  }, []);
  // The page the settings window covers, and goes back to when it closes.
  const [under, setUnder] = useState<{ tab: Tab; sub: Sub | null; backTo: 'Home' | 'More'; device: string | null }>({ tab: 'Home', sub: null, backTo: 'More', device: null });
  const inSettings = tab === 'More' && sub !== null && SETTINGS_IDS.includes(sub);
  const open = (to: Tab, s: Sub | null = null, from: 'Home' | 'More' = 'More') => {
    if (s && SETTINGS_IDS.includes(s) && !inSettings) setUnder({ tab, sub, backTo, device: pickedDevice });
    setPickedDevice(null);
    setTab(to);
    setSub(s);
    setBackTo(from);
    if (s) setUsage(countUse(s));
    else if (to === 'Send' || to === 'Received') setUsage(countUse(to));
  };
  const openPage = (id: PageId, from: 'Home' | 'More' = 'More') =>
    id === 'Home' || id === 'Send' || id === 'Received' ? open(id) : open('More', id, from);
  const [state, setState] = useState<AppState | null>(null);
  // Android tablets (shortest side 600 dp or more) get the sidebar layout at any width; phones keep
  // the bottom tabs. "md.layout" (phone | tablet) overrides the guess.
  const forced = localStorage.getItem('md.layout');
  const tablet = state?.platform === 'android' && (forced ? forced === 'tablet' : Math.min(screen.width, screen.height) >= 600);
  const [tabletDock, setTabletDock] = useState<'auto' | 'always' | 'off'>(
    () => (localStorage.getItem('md.tablet.dock') as 'auto' | 'always' | 'off' | null) ?? 'auto',
  );
  const [settingsFab, setSettingsFab] = useState<boolean>(
    () => localStorage.getItem('md.settings.fab') !== 'off',
  );
  useEffect(() => {
    const syncDock = () => {
      setTabletDock((localStorage.getItem('md.tablet.dock') as 'auto' | 'always' | 'off' | null) ?? 'auto');
      setSettingsFab(localStorage.getItem('md.settings.fab') !== 'off');
    };
    window.addEventListener('md-tablet-dock', syncDock);
    return () => window.removeEventListener('md-tablet-dock', syncDock);
  }, []);
  useEffect(() => {
    const cl = document.documentElement.classList;
    cl.toggle('tablet', tablet);
    cl.toggle('tablet-dock-auto', tablet && tabletDock === 'auto');
    cl.toggle('tablet-dock-on', tablet && tabletDock === 'always');
    cl.toggle('tablet-dock-off', tablet && tabletDock === 'off');
  }, [tablet, tabletDock]);
  const wide = wideWindow || tablet;
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [pickedDevice, setPickedDevice] = useState<string | null>(null);
  const [gdState, setGdState] = useState<GDriveStateView | null>(null);
  const [driveTabReq, setDriveTabReq] = useState<{ tab: DriveSubTab; seq: number } | undefined>(undefined);
  const nextId = useRef(1);

  const refreshGd = useCallback(async () => {
    if (!window.meshdrop.gdriveState) return;
    try {
      setGdState(await window.meshdrop.gdriveState('summary'));
    } catch {
      /* ignore transient ipc errors */
    }
  }, []);

  const driveSummary = summarizeDrive(gdState);
  useEffect(() => {
    if (!window.meshdrop.gdriveState) return;
    void refreshGd();
    const ms = driveSummary.isSyncing ? 1500 : 5000;
    const id = setInterval(() => void refreshGd(), ms);
    return () => clearInterval(id);
  }, [refreshGd, driveSummary.isSyncing]);

  const openDrive = useCallback(
    (driveTab: DriveSubTab = 'browse', from: 'Home' | 'More' = 'More') => {
      setPickedDevice(null);
      setDriveTabReq((prev) => ({ tab: driveTab, seq: (prev?.seq ?? 0) + 1 }));
      open('More', 'Google Drive', from);
    },
    [],
  );

  const toast = useCallback((text: string, kind: ToastItem['kind']) => {
    const id = nextId.current++;
    setToasts((l) => [...l.slice(-3), { id, text, kind }]);
    setTimeout(() => setToasts((l) => l.filter((x) => x.id !== id)), kind === 'error' ? 8000 : 3000);
  }, []);
  const missingDriveWarning = useRef(false);
  useEffect(() => {
    if (driveSummary.missingSources > 0 && !missingDriveWarning.current) {
      missingDriveWarning.current = true;
      toast('Google Drive uploads paused because their source files moved or are unavailable. See Drive → Uploads.', 'info');
    } else if (driveSummary.missingSources === 0) {
      missingDriveWarning.current = false;
    }
  }, [driveSummary.missingSources, toast]);

  const run: Run = useCallback(
    async (fn, ok) => {
      try {
        const r = await fn();
        if (typeof r === 'string') toast(r, 'info');
        else if (ok) toast(ok, 'info');
        return r;
      } catch (x) {
        toast(errorText(x), 'error');
        return undefined;
      }
    },
    [toast],
  );

  // Android back button: the page steps back first (a page opened from Home → Home, a More page →
  // More, another tab → Home); only on Home itself does the app go to the background (MainActivity
  // asks window.__mdBack).
  const nav = useRef({ tab, sub, backTo });
  nav.current = { tab, sub, backTo };
  const closeWindow = useRef<(() => void) | null>(null);
  useEffect(() => {
    const w = window as unknown as { __mdBack?: () => boolean };
    w.__mdBack = () => {
      // The settings window (tablet) closes first, back to the page under it.
      if (closeWindow.current) {
        closeWindow.current();
        closeWindow.current = null;
        return true;
      }
      const { tab: cur, sub: s, backTo: b } = nav.current;
      // nav.current moves at once too: a second back before the next render must see this step.
      if (s !== null && b === 'More') {
        nav.current = { tab: cur, sub: null, backTo: b };
        setSub(null);
        return true;
      }
      if (cur !== 'Home' || s !== null) {
        nav.current = { tab: 'Home', sub: null, backTo: 'More' };
        open('Home');
        return true;
      }
      return false;
    };
    return () => {
      delete w.__mdBack;
    };
  }, []);

  // Android: its engine does not ask other devices for their battery, storage and signal (the
  // desktop's does), so the app asks: each online paired device, at most once a minute.
  const asked = useRef(new Map<string, number>());
  const devs = useRef(state?.devices);
  devs.current = state?.devices;
  useEffect(() => {
    if (state?.platform !== 'android') return;
    const tick = () => {
      const now = Date.now();
      for (const d of devs.current ?? []) {
        if (!d.trusted || d.reach === 'offline' || d.role === 'localsend' || d.role === 'addon') {
          asked.current.delete(d.deviceId); // asked again as soon as it is back
          continue;
        }
        if (now - (asked.current.get(d.deviceId) ?? 0) < 60_000) continue;
        asked.current.set(d.deviceId, now);
        window.meshdrop.appSend(d.deviceId, { kind: 'status' }).catch(() => {});
      }
    };
    tick();
    const timer = setInterval(tick, 10_000);
    return () => clearInterval(timer);
  }, [state?.platform]);

  // Files shared into MeshDrop (Android share menu, Files → Send with MeshDrop): show the Send page.
  useEffect(() => {
    if ((state?.sharedPending ?? 0) > 0) open('Send');
  }, [state?.sharedPending]);

  // Android: an invite link opened the app: show the Mesh page with it in the join box.
  useEffect(() => {
    if (state?.joinLink) open('More', 'Devices');
  }, [state?.joinLink]);

  useEffect(() => {
    const off = window.meshdrop.onState(setState);
    const poll = () =>
      void window.meshdrop.getState().then(setState, () => {
        setTimeout(poll, 300); // the controller is still starting
      });
    poll();
    return off;
  }, []);

  /** The pages this device has (some need a platform part or an add-on switched on). */
  const has = (p: PageInfo): boolean =>
    !(p.id === 'Phone sign-in' && (!window.meshdrop.phoneLoginStatus || /Windows NT/.test(navigator.userAgent))) &&
    !(p.id === 'Guests' && !state?.guest) &&
    !(p.id === 'Connection' && !window.meshdrop.connectStart) &&
    !(p.id === 'Sync' && !state?.sync) &&
    !(p.id === 'Watch party' && !window.meshdrop.watchCreate) &&
    !(p.id === 'Share to Xiaomi' && !window.meshdrop.qrShareStatus) &&
    // Messages, Calls, Android Desk & Mirroring and Extendo run built-in on Linux PC; Extendo also on Android
    !((p.id === 'Messages' || p.id === 'Calls') && (!window.meshdrop.phoneDial || /Windows NT/.test(navigator.userAgent))) &&
    !((p.id === 'Android Desk' || p.id === 'Phone mirror') && (!window.meshdrop.deskLaunch || /Windows NT/.test(navigator.userAgent))) &&
    !(p.id === 'With PC' && state?.platform !== 'android') &&
    // On the phone, Extendo is a card on With your PC
    !(p.id === 'Extendo' && state?.platform === 'android') &&
    !(p.id === 'Extendo' && (!window.meshdrop.extendoStart || /Windows NT/.test(navigator.userAgent)));
  const pages = PAGES.filter(has);
  const status = !state
    ? ''
    : state.mode === 'client-only'
      ? t('Receiving is handled by the Reefora Drop background service')
      : state.error
        ? t('Not receiving')
        : state.receiving
          ? t('Receiving as {name}', { name: state.self.alias })
          : t('Receiving paused');
  const trusted = state ? state.devices.filter((d) => d.trusted && d.role !== 'localsend' && d.role !== 'addon') : [];
  const online = trusted.filter((d) => d.reach !== 'offline').length;
  // First-time Android onboarding: once a device connects from the initial Connection page, return to Home.
  useEffect(() => {
    if (onboardingConnect && trusted.length > 0) {
      setOnboardingConnect(false);
      open('Home');
    }
  }, [onboardingConnect, trusted.length]);
  const notes = (state?.phoneNotes ?? []).length;
  const missing = state ? permissionsMissing(state) : 0;
  const isActive = (id: PageId) =>
    !pickedDevice &&
    (id === 'Home' || id === 'Send' || id === 'Received'
      ? tab === id
      : tab === 'More' && (id === 'General' ? sub !== null && SETTINGS_TAB_IDS.has(sub) : sub === id));
  // Home's "Most used": the four pages opened most here (at least 3 times), only those this device shows.
  const shown = new Set<string>(pages.map((p) => p.id));
  const frequent = Object.entries(usage)
    .filter(([p, n]) => n >= 3 && shown.has(p))
    .sort((a, b) => b[1] - a[1])
    .slice(0, 4)
    .map(([p]) => ({
      label: PAGE[p as PageId].name,
      icon: PAGE[p as PageId].icon,
      onOpen: () => openPage(p as PageId, 'Home'),
    }));

  const dot = (id: PageId) =>
    id === 'General' && missing > 0 ? <span className="nav-dot warn" aria-label={t('Needs attention')} /> :
    id === 'Remote' && notes > 0 ? <span className="nav-count">{notes}</span> :
    id === 'Transfers' && (state?.outbox.length ?? 0) > 0 ? <span className="nav-count">{state!.outbox.length}</span> :
    null;
  const navButton = (p: PageInfo, core = false) => (
    <button
      key={p.id}
      className={`nav-item${isActive(p.id) ? ' active' : ''}${core ? '' : ' side-only'}${p.id === 'Received' ? ' phone-hide' : ''}`}
      onClick={() => {
        setPickedDevice(null);
        openPage(p.id);
      }}
      aria-current={isActive(p.id) ? 'page' : undefined}
    >
      <PageIcon id={p.id} />
      <span className="nav-label">
        {p.id === 'Send' ? (
          <>
            <span className="phone-hide">{t(p.name)}</span>
            <span className="phone-only-inline">{t('Transfer')}</span>
          </>
        ) : p.id === 'General' ? (
          t('Settings')
        ) : (
          t(p.name)
        )}
      </span>
      {state?.platform !== 'android' && (
        (p.id === 'Android Desk' && /Linux/.test(navigator.userAgent))
        || (p.id === 'Home' && /Windows NT/.test(navigator.userAgent))
      ) && <NewStamp feature={p.id === 'Android Desk' ? 'androidDesk' : 'phoneMusic'} />}
      <PageStamp page={p.id} />
      {dot(p.id)}
    </button>
  );
  // Centralize all settings pages (General, Appearance, Received files, Clipboard, Notifications,
  // Network, No Wi-Fi) under one single "Settings" menu item across phone, tablet & desktop; About stays standalone.
  const menuPages = pages.filter((p) => p.group !== 'settings' || p.id === 'General');
  // on a phone, the "phone" group holds what it does with the PC
  const groupName = (g: PageInfo['group']) => (g === 'phone' && state?.platform === 'android' ? mark('With your PC') : GROUP_NAME[g]);
  const groups = (['main', 'phone', 'across', 'share', 'devices', 'settings', 'end'] as const)
    .map((g) => ({ g, list: menuPages.filter((p) => p.group === g) }))
    .filter((x) => x.list.length > 0);
  const search = (
    <Search
      pages={pages}
      onPick={(id, key) => {
        setPickedDevice(null);
        openPage(id);
        if (key) flash(key);
      }}
    />
  );
  const sideDevices = [...trusted]
    .filter((d) => state?.platform === 'android' || d.role !== 'hub')
    .sort((a, b) => Number(a.reach === 'offline') - Number(b.reach === 'offline'));
  const settingsWindow = wide && inSettings && !pickedDevice;
  const view = settingsWindow ? under : { tab, sub, backTo, device: pickedDevice };
  const closeSettings = () => {
    setTab(under.tab);
    setSub(under.sub);
    setBackTo(under.backTo);
    setPickedDevice(under.device);
    nav.current = { tab: under.tab, sub: under.sub, backTo: under.backTo };
  };
  closeWindow.current = settingsWindow ? closeSettings : null;
  const activeDeviceView = view.device ? (sideDevices.find((d) => d.deviceId === view.device) ?? null) : null;
  const hasDesktopDrive = Boolean(window.meshdrop.gdriveState);
  const drivePinnedTop = hasDesktopDrive && (driveSummary.isSyncing || driveSummary.hasPaused);
  const driveActiveNav = isActive('Google Drive');
  const driveTargetTab: DriveSubTab =
    driveSummary.activeUploads > 0 || driveSummary.pausedUploads > 0
      ? 'uploads'
      : driveSummary.activeDownloads > 0 || driveSummary.pausedDownloads > 0
        ? 'downloads'
        : 'browse';

  const sideDriveCard = hasDesktopDrive ? (
    <div className="side-dev-wrap">
      <button
        type="button"
        className={`side-dev side-dev-gdrive${driveActiveNav ? ' active' : ''}${driveSummary.isSyncing ? ' gdrive-live' : driveSummary.hasPaused ? ' gdrive-paused' : !driveSummary.authenticated ? ' away' : ''}`}
        onClick={() => openDrive(driveTargetTab)}
      >
        <span className="side-dev-ico gdrive" aria-hidden="true">
          <GoogleDriveLogo />
        </span>
        <span className="side-dev-text">
          <span className="side-dev-row">
            <span className="side-dev-name">Google Drive</span>
            {(driveSummary.isSyncing || driveSummary.hasPaused) && (
              <span className="side-dev-pct">{driveSummary.pct.toFixed(0)}%</span>
            )}
          </span>
          <span className="side-dev-sub">
            <span
              className={`status-dot${driveSummary.isSyncing ? ' on' : driveSummary.hasPaused ? ' warn' : driveSummary.authenticated ? ' on' : ''}`}
              aria-hidden="true"
            />
            {driveSummary.isSyncing ? (
              <span className="side-dev-ellipsis">
                {driveSummary.activeUploads > 0 && driveSummary.activeDownloads > 0
                  ? `↑${driveSummary.activeUploads} ↓${driveSummary.activeDownloads}`
                  : driveSummary.activeUploads > 0
                    ? `Uploading ${driveSummary.activeUploads}`
                    : `Downloading ${driveSummary.activeDownloads}`}
                {driveSummary.speedBps > 0 ? ` · ${fmtBytes(driveSummary.speedBps)}/s` : ''}
              </span>
            ) : driveSummary.hasPaused ? (
              <span className="side-dev-ellipsis">
                Paused · {driveSummary.pausedUploads + driveSummary.pausedDownloads} item(s)
              </span>
            ) : driveSummary.authenticated ? (
              <span className="side-dev-ellipsis">
                {driveSummary.quotaLimitBytes > 0
                  ? `${fmtBytes(driveSummary.quotaUsageBytes)} / ${fmtBytes(driveSummary.quotaLimitBytes)}`
                  : driveSummary.liveRulesCount > 0
                    ? `Live Sync (${driveSummary.liveRulesCount})`
                    : 'Connected'}
              </span>
            ) : (
              'Not connected'
            )}
          </span>
          {(driveSummary.isSyncing || driveSummary.hasPaused) && (
            <span className="side-dev-prog" aria-hidden="true">
              <span
                className={driveSummary.hasPaused ? 'paused' : ''}
                style={{ width: `${Math.max(2, driveSummary.pct)}%` }}
              />
            </span>
          )}
        </span>
      </button>
    </div>
  ) : null;

  return (
    <div className="app">
      <BgArt />
      <QuickPrefs className="qp-float" />
      <aside className="sidebar">
        <div className="brand">
          <span className="logo" aria-hidden="true" />
          <span className="brand-text">
            Reefora Drop
            {state && (
              <span className="brand-status">
                <span className={`status-dot${state.receiving ? ' on' : ''}`} aria-hidden="true" />
                {online === 1 ? t('1 device online') : t('{n} devices online', { n: online })}
              </span>
            )}
          </span>
        </div>
        <div className="side-only side-search">{search}</div>
        {(sideDevices.length > 0 || hasDesktopDrive) && (
          <div className="side-only side-devices" aria-label={t('Connected devices')}>
            {drivePinnedTop && sideDriveCard}
            {sideDevices.map((d) => {
              const st = state?.deviceStatus?.[d.deviceId];
              const away = d.reach === 'offline';
              const active = pickedDevice === d.deviceId;
              return (
                <div key={d.deviceId} className="side-dev-wrap">
                  <button
                    type="button"
                    className={`side-dev${active ? ' active' : ''}${away ? ' away' : ''}`}
                    onClick={() => {
                      setPickedDevice(d.deviceId);
                      void window.meshdrop.kvmAdbRefresh?.().catch(() => undefined);
                    }}
                  >
                    <span className="side-dev-ico" aria-hidden="true">
                      <Glyph d={d.deviceType === 'desktop' || d.deviceType === 'headless' ? 'M2 4h20v13H2zM8 21h8M12 17v4' : 'M7 2h10v20H7zM11 18h2'} />
                    </span>
                    <span className="side-dev-text">
                      <span className="side-dev-name">{d.alias}</span>
                      <span className="side-dev-sub">
                        <span className={`status-dot${away ? '' : ' on'}`} aria-hidden="true" />
                        {away ? t('Away') : d.reach === 'bt' ? t('Bluetooth') : t('Nearby')}
                        {st?.battery ? ` · ${st.battery.level}%${st.battery.charging ? ' ⚡' : ''}` : ''}
                      </span>
                    </span>
                  </button>
                  {state && state.platform !== 'android' && <DeviceApps state={state} run={run} deviceId={d.deviceId} />}
                </div>
              );
            })}
            {!drivePinnedTop && sideDriveCard}
          </div>
        )}
        <nav className="nav" aria-label={t('Pages')}>
          {groups.map(({ g, list }) => (
            <div key={g} className={`nav-group${g === 'main' ? '' : ' side-only'}`}>
              {groupName(g) && <div className="nav-group-title">{t(groupName(g))}</div>}
              {list.map((p) => navButton(p, g === 'main'))}
            </div>
          ))}
          <button
            className={`nav-item phone-only-tab${tab === 'More' && sub === 'Device files' ? ' active' : ''}`}
            onClick={() => open('More', 'Device files')}
            aria-current={tab === 'More' && sub === 'Device files' ? 'page' : undefined}
          >
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M3 6h6l2 2h10v11H3zM12 11v5M9.5 13.5 12 16l2.5-2.5" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Files')}</span>
          </button>
          <button
            className={`nav-item phone-only-tab${tab === 'More' && sub === 'With PC' ? ' active' : ''}`}
            onClick={() => open('More', 'With PC')}
            aria-current={tab === 'More' && sub === 'With PC' ? 'page' : undefined}
          >
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Mirror')}</span>
          </button>
          <button
            className={`nav-item more-tab${tab === 'More' && sub !== 'Device files' && sub !== 'With PC' ? ' active' : ''}`}
            onClick={() => open('More')}
            aria-current={tab === 'More' && !sub ? 'page' : undefined}
          >
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M5 12h.01M12 12h.01M19 12h.01" className="nav-icon dots" />
            </span>
            <span className="nav-label">{t('More')}</span>
          </button>
        </nav>
        {state && <div className="side-only side-status muted">{status}</div>}
      </aside>
      <header className="appbar">
        <span className="brand">
          <span className="logo" aria-hidden="true" />
          Reefora Drop
        </span>
        <QuickPrefs />
        <button
          className={`icon-btn${tab === 'More' && sub === 'Remote' ? ' active' : ''}`}
          aria-label={notes ? t('{n} notifications from your phone', { n: notes }) : t('Remote control')}
          title={t('Remote control')}
          onClick={() => open('More', 'Remote', 'Home')}
        >
          <Glyph d="M7 3h10v18H7zM12 17h.01M10 7h4M9 11h6" />
          {notes > 0 && <span className="icon-badge">{notes}</span>}
        </button>
        <button
          className={`icon-btn${tab === 'More' && sub === 'Devices' ? ' active' : ''}`}
          aria-label={t('Connect device')}
          title={t('Scan & connect')}
          onClick={() => open('More', 'Devices', 'Home')}
        >
          <Glyph d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71" />
        </button>
      </header>
      <main className="content" inert={settingsWindow}>
        {state?.error && (
          <div className="banner error" role="alert">
            {state.error}
          </div>
        )}
        {!state ? (
          <p className="muted">{t('Starting…')}</p>
        ) : activeDeviceView ? (
          <DeviceControlView key={activeDeviceView.deviceId} state={state} run={run} device={activeDeviceView} onBack={() => setPickedDevice(null)} />
        ) : view.tab === 'Home' ? (
          <Home
            state={state}
            run={run}
            wide={wide}
            frequent={frequent}
            gd={gdState}
            onRefreshGd={refreshGd}
            onOpenDrive={(driveTab) => openDrive(driveTab, 'Home')}
            go={(to) => ('tab' in to ? open(to.tab) : openPage(to.sub === 'Settings' ? 'General' : (to.sub as PageId), 'Home'))}
          />
        ) : view.tab === 'Send' ? (
          state.platform !== 'android' && wide ? (
            <Devices state={state} run={run} />
          ) : (
            <div className="phone-transfer-feed">
              <Devices state={state} run={run} />
              <div className="phone-feed-divider">
                <h2>{t('Received')}</h2>
                {state.received.length > 0 && <span className="muted">{state.received.length}</span>}
              </div>
              <Inbox state={state} run={run} />
            </div>
          )
        ) : view.tab === 'Received' ? (
          <Inbox state={state} run={run} />
        ) : view.sub === null ? (
          <>
            <h1 className="page-title">{t('More')}</h1>
            <div className="more-search">{search}</div>
            {groups
              .filter(({ g }) => g !== 'main')
              .map(({ g, list }) => (
                <section key={g} className="more-group">
                  {groupName(g) && <h2 className="sgroup-title">{t(groupName(g))}</h2>}
                  <ul className="menu">
                    {list.map((p) => (
                      <li key={p.id}>
                        <button className="menu-item" onClick={() => open('More', p.id as Sub)}>
                          <PageIcon id={p.id} size="lg" />
                          <span className="menu-text">
                            <span className="menu-title">{p.id === 'General' ? t('Settings') : t(p.name)}</span>
                            <span className="muted menu-hint">
                              {p.id === 'General'
                                ? t('General, Appearance, Received files, Clipboard, Notifications, Network & No Wi-Fi')
                                : t(p.hint)}
                            </span>
                          </span>
                          {dot(p.id)}
                          <span className="menu-chev" aria-hidden="true">›</span>
                        </button>
                      </li>
                    ))}
                  </ul>
                </section>
              ))}
          </>
        ) : (
          <SubPage
            key={view.sub}
            sub={view.sub}
            state={state}
            run={run}
            back={wide ? undefined : view.backTo === 'Home' ? mark('Home') : mark('More')}
            onBack={() => (view.backTo === 'Home' ? open('Home') : setSub(null))}
            go={(s) => open('More', s)}
            driveTabReq={driveTabReq}
          />
        )}
      </main>
      {state && settingsWindow && (
        <SettingsWindow
          page={sub}
          onPick={(id, key) => {
            openPage(id);
            if (key) flash(key);
          }}
          onClose={closeSettings}
          dot={dot}
        >
          <SettingsSection sub={sub} state={state} run={run} go={(s) => open('More', s)} />
        </SettingsWindow>
      )}
      {tablet && tabletDock !== 'off' && (
        <nav className="tablet-float-dock" aria-label={t('Quick navigation')}>
          <button className={`nav-item${tab === 'Home' ? ' active' : ''}`} onClick={() => open('Home')}>
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M3 10.5 12 3l9 7.5V20a1 1 0 0 1-1 1h-5v-6H9v6H4a1 1 0 0 1-1-1z" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Home')}</span>
          </button>
          <button className={`nav-item${tab === 'Send' ? ' active' : ''}`} onClick={() => open('Send')}>
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M4 12l16-8-6 16-2-7-8-1z" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Transfer')}</span>
          </button>
          <button className={`nav-item${tab === 'More' && sub === 'Device files' ? ' active' : ''}`} onClick={() => open('More', 'Device files')}>
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M3 6h6l2 2h10v11H3zM12 11v5M9.5 13.5 12 16l2.5-2.5" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Files')}</span>
          </button>
          <button className={`nav-item${tab === 'More' && sub === 'With PC' ? ' active' : ''}`} onClick={() => open('More', 'With PC')}>
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M2 4h13v10H2zM6 18h5M8.5 14v4M17 7h5v13h-5zM19.5 17h.01" className="nav-icon" />
            </span>
            <span className="nav-label">{t('Mirror')}</span>
          </button>
          <button className={`nav-item${tab === 'More' && sub !== 'Device files' && sub !== 'With PC' ? ' active' : ''}`} onClick={() => open('More')}>
            <span className="nav-pill" aria-hidden="true">
              <Glyph d="M5 12h.01M12 12h.01M19 12h.01" className="nav-icon dots" />
            </span>
            <span className="nav-label">{t('More')}</span>
          </button>
        </nav>
      )}
      {state?.platform === 'android' && settingsFab && !setup && (
        <button
          type="button"
          className={`settings-fab${tab === 'More' && sub !== null && SETTINGS_TAB_IDS.has(sub) ? ' active' : ''}`}
          aria-label={t('Settings')}
          title={t('Settings')}
          onClick={() => open('More', 'General', 'Home')}
        >
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <circle cx="12" cy="12" r="3" />
            <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09a1.65 1.65 0 0 0-1-1.51 1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09a1.65 1.65 0 0 0 1.51-1 1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33h.01a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82v.01a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
          </svg>
        </button>
      )}
      {state && setup && (
        <Setup
          state={state}
          run={run}
          onDone={() => {
            setSetup(false);
            if (state.platform === 'android' && trusted.length === 0) {
              setOnboardingConnect(true);
              open('More', 'Devices', 'Home');
            }
          }}
        />
      )}
      {state?.guest?.offers[0] && <GuestOffer key={state.guest.offers[0].id} offer={state.guest.offers[0]} run={run} />}
      <LiveSyncDeleteGuard run={run} />
      <ReleaseNotesAfterUpdate ready={Boolean(state) && !setup} />
      <Toasts items={toasts} onClose={(id) => setToasts((l) => l.filter((x) => x.id !== id))} />
    </div>
  );
}

function LiveSyncDeleteGuard({ run }: { run: Run }) {
  const [alertRule, setAlertRule] = useState<{
    id: string;
    localPath: string;
    driveFolderName: string;
    count: number;
    totalTracked: number;
    reason: string;
    detectedAt: number;
  } | null>(null);
  const [dismissedKey, setDismissedKey] = useState<string | null>(null);

  useEffect(() => {
    const api = window.meshdrop;
    if (!api?.gdriveState) return;
    let alive = true;
    const check = async () => {
      try {
        const s = await api.gdriveState!('summary');
        if (!alive) return;
        const found = s.liveRules.find((r) => r.pendingDelete);
        if (found && found.pendingDelete) {
          setAlertRule({
            id: found.id,
            localPath: found.localPath,
            driveFolderName: found.driveFolderName,
            count: found.pendingDelete.count,
            totalTracked: found.pendingDelete.totalTracked,
            reason: found.pendingDelete.reason,
            detectedAt: found.pendingDelete.detectedAt,
          });
        } else {
          setAlertRule(null);
        }
      } catch {
        // ignore transient poll errors
      }
    };
    void check();
    const timer = setInterval(() => void check(), 4000);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, []);

  if (!alertRule) return null;
  const key = `${alertRule.id}:${alertRule.detectedAt}`;
  if (dismissedKey === key) return null;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Live Sync Deletion Protection"
      style={{
        position: 'fixed',
        inset: 0,
        zIndex: 9999,
        background: 'rgba(8, 12, 24, 0.72)',
        backdropFilter: 'blur(6px)',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        padding: 20,
      }}
    >
      <div
        className="card"
        style={{
          maxWidth: 480,
          width: '100%',
          padding: 20,
          borderRadius: 14,
          border: '1px solid rgba(239, 68, 68, 0.55)',
          boxShadow: '0 20px 50px rgba(0, 0, 0, 0.45)',
        }}
      >
        <div className="row space" style={{ alignItems: 'flex-start', marginBottom: 10 }}>
          <div style={{ fontWeight: 700, fontSize: 16, color: '#fca5a5' }}>
            ⚠️ Live Sync Deletion Protection
          </div>
          <button
            type="button"
            aria-label="Close warning"
            onClick={() => setDismissedKey(key)}
            style={{ padding: '2px 8px', fontSize: 16, lineHeight: 1 }}
          >
            ×
          </button>
        </div>
        <div style={{ fontSize: 13, marginBottom: 8 }}>
          <strong>{alertRule.localPath}</strong> → Google Drive: <strong>{alertRule.driveFolderName}</strong>
        </div>
        <div className="muted" style={{ fontSize: 13, marginBottom: 16, lineHeight: 1.45 }}>
          {alertRule.reason} ({alertRule.count} of {alertRule.totalTracked} tracked files affected).
          Nothing has been deleted from Google Drive yet. What would you like to do?
        </div>
        <div className="row" style={{ gap: 8, flexWrap: 'wrap' }}>
          <button
            type="button"
            style={{ background: '#16a34a', color: '#fff', borderColor: '#22c55e' }}
            onClick={() =>
              void run(async () => {
                await window.meshdrop.gdriveLiveConfirmDelete!(alertRule.id, false);
                setAlertRule(null);
                return 'Kept files safe on Google Drive.';
              })
            }
          >
            Keep on Google Drive
          </button>
          <button
            type="button"
            style={{ background: '#2563eb', color: '#fff', borderColor: '#3b82f6' }}
            onClick={() =>
              void run(async () => {
                const picked = await window.meshdrop.pickFolder();
                if (!picked) return;
                const s = await window.meshdrop.gdriveLiveRelink!(alertRule.id, picked);
                setAlertRule(null);
                return s.liveRules.find((r) => r.id === alertRule.id)?.lastStatus ?? 'Re-linked folder.';
              })
            }
          >
            Re-link Moved Folder
          </button>
          <button
            type="button"
            style={{ background: '#dc2626', color: '#fff', borderColor: '#ef4444' }}
            onClick={() =>
              void run(async () => {
                await window.meshdrop.gdriveLiveConfirmDelete!(alertRule.id, true);
                setAlertRule(null);
                return `Moved ${alertRule.count} ${alertRule.count === 1 ? 'file' : 'files'} to Drive Trash.`;
              })
            }
          >
            Move {alertRule.count} to Drive Trash
          </button>
        </div>
      </div>
    </div>
  );
}
