// Shared keyboard and mouse in the Rust core (packages/core-rs/src/kvm.rs): the app's end of it. The same
// shape as `Kvm` in kvm.ts, which does it all without the core. The core reads the capture helper, moves the
// pointer and talks to adb; it asks here for app messages to a phone and a phone's address.
import QRCode from 'qrcode';
import { coreCall, onCoreKvm } from '@meshdrop/core/src/rust-engine.ts';
import { t } from './i18n.ts';
import type { AdbDevice, KvmDeps } from './kvm.ts';
import type { KvmView } from '../shared/api.ts';

export interface CoreKvmDeps extends Pick<KvmDeps, 'settings' | 'appSend' | 'lanHost' | 'changed'> {
  /** The capture helper's command, and adb's. */
  helper: string[];
  adb?: string;
  /** Finds phones on the network when adb itself cannot (`Adb.find` in kvm.ts). */
  find?: string[];
  /** Look whether this user may read the mice and keyboards (tests do not). */
  check?: boolean;
}

interface News {
  view?: KvmView & { qrPair?: { payload?: string } };
  done?: number;
  ask?: number;
  device?: string;
  msg?: Record<string, unknown>;
  value?: unknown;
  error?: string;
}

interface Qr {
  payload: string;
  svg: Promise<string>;
  ready?: string;
}

export class CoreKvm {
  #d: CoreKvmDeps;
  #id: number;
  #off: () => void;
  #view: KvmView = { running: false, adb: [], direct: true, directRule: false };
  #qr: Qr | undefined;
  #calls = new Map<number, { resolve(value: unknown): void; reject(error: Error): void }>();
  #next = 1;
  #over = false;

  constructor(deps: CoreKvmDeps) {
    this.#d = deps;
    this.#id = coreCall<number>('kvm', { do: 'start', helper: deps.helper, adb: deps.adb ?? 'adb', find: deps.find ?? [], check: deps.check === true, settings: deps.settings() });
    // its events come later on this thread, so none is missed
    this.#off = onCoreKvm(this.#id, (news) => this.#hear(news as News));
  }

  view(): KvmView {
    return this.#view;
  }

  /** Input access changed ("Set up once"): start the helper again. */
  restart(): void {
    this.#do('restart');
  }

  /** Settings changed: start, stop or re-aim the capture. */
  apply(): void {
    this.#do('set', { settings: this.#d.settings() });
  }

  /** Waits for the next keys pressed together on this PC (the new switch shortcut): e.g. "super+44". */
  record(): Promise<string> {
    return this.#ask<string>('record');
  }

  /** Back home now (the Remote page's button, the tray). */
  release(): void {
    this.#do('release');
  }

  async refreshAdb(): Promise<AdbDevice[]> {
    await this.#ask('devices');
    return this.#view.adb;
  }

  async pairAdb(hostPort: string, code: string): Promise<void> {
    await this.#ask('pair', { to: hostPort, code });
  }

  /** Shows a wireless debugging QR code until the phone scans it and pairs. */
  async startQrPair(): Promise<void> {
    await this.#ask('qrStart');
    await this.#qr?.svg;
  }

  stopQrPair(): void {
    this.#do('qrStop');
  }

  dispose(): void {
    if (this.#over) return;
    this.#over = true;
    const phones = coreCall<string[]>('kvm', { do: 'quit', id: this.#id });
    this.#off();
    for (const c of this.#calls.values()) c.reject(new Error(t('Not available on this PC.')));
    this.#calls.clear();
    for (const id of phones) void this.#d.appSend(id, { kind: 'kvm-stop' }).catch(() => undefined);
  }

  #do(what: string, args: object = {}): void {
    if (!this.#over) coreCall('kvm', { do: what, id: this.#id, ...args });
  }

  #ask<T>(what: string, args: object = {}): Promise<T> {
    if (this.#over) return Promise.reject(new Error(t('Not available on this PC.')));
    const call = this.#next++;
    return new Promise<T>((resolve, reject) => {
      this.#calls.set(call, { resolve: resolve as (value: unknown) => void, reject });
      this.#do(what, { call, ...args });
    });
  }

  #hear(n: News): void {
    if (n.view) this.#show(n.view);
    else if (n.done !== undefined) {
      const c = this.#calls.get(n.done);
      this.#calls.delete(n.done);
      if (n.error !== undefined) c?.reject(new Error(t(n.error)));
      else c?.resolve(n.value);
    } else if (n.ask !== undefined) {
      const answer: Promise<unknown> = n.msg ? this.#d.appSend(n.device!, n.msg) : this.#d.lanHost(n.device!);
      answer.then(
        (value) => this.#do('answer', { ask: n.ask, value }),
        (e: unknown) => this.#do('answer', { ask: n.ask, error: e instanceof Error ? e.message : String(e) }),
      );
    }
  }

  #show(view: NonNullable<News['view']>): void {
    const { qrPair, ...rest } = view;
    const v: KvmView = { ...rest, ...(rest.error ? { error: t(rest.error) } : {}) };
    const payload = qrPair?.payload;
    if (payload && this.#qr?.payload !== payload) {
      const qr: Qr = this.#qr = { payload, svg: QRCode.toString(payload, { type: 'svg', margin: 1 }) };
      void qr.svg.then((svg) => {
        qr.ready = svg;
        if (this.#qr !== qr || this.#view.qrPair?.state !== 'waiting') return;
        this.#view = { ...this.#view, qrPair: { state: 'waiting', svg } };
        this.#d.changed();
      });
    }
    if (!qrPair) this.#qr = undefined;
    else v.qrPair = { state: qrPair.state, ...(payload && this.#qr?.ready ? { svg: this.#qr.ready } : {}), ...(qrPair.message ? { message: t(qrPair.message) } : {}) };
    this.#view = v;
    this.#d.changed();
  }
}
