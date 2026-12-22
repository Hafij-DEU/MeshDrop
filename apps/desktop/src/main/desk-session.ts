// Android Desk's windows live in the Rust helper (`meshdrop-helper desk`, native/helper/src/desk.rs): one
// process while the app runs, JSON lines both ways. This is the app's end of it.
import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import { createInterface } from 'node:readline';
import type { DeskWindowView } from '../shared/api.ts';

export interface DeskSetup {
  /** scrcpy with MeshDrop's toolbar, any scrcpy, and the plain one. */
  toolbar?: string;
  engine?: string;
  plain?: string;
  /** The icon dumper, the icon cache, and where phones' own settings are kept while they are held awake. */
  dex?: string;
  icons: string;
  hold: string;
  dark: boolean;
}

interface Waiting {
  resolve: (value: never) => void;
  reject: (error: Error) => void;
}

export class DeskSession {
  /** The open windows, as last heard. */
  windows: DeskWindowView[] = [];
  #child: ChildProcessWithoutNullStreams;
  #waiting = new Map<number, Waiting>();
  #next = 1;
  #ended: Promise<void>;
  over = false;

  constructor(bin: string, setup: DeskSetup, env: NodeJS.ProcessEnv, onProblem: (error: Error) => void) {
    const child = this.#child = spawn(bin, ['desk'], { env });
    child.stdin.on('error', () => {}); // it ended; `close` says so
    child.stderr.on('data', (d: Buffer) => console.debug('Android Desk:', d.toString().trim()));
    createInterface({ input: child.stdout }).on('line', (line) => {
      const m = JSON.parse(line) as { id?: number; value?: never; error?: string; windows?: DeskWindowView[]; problem?: string };
      if (m.windows) this.windows = m.windows;
      if (m.problem !== undefined) onProblem(new Error(m.problem));
      const w = m.id === undefined ? undefined : this.#waiting.get(m.id);
      if (!w) return;
      this.#waiting.delete(m.id!);
      if (m.error !== undefined) w.reject(new Error(m.error));
      else w.resolve(m.value!);
    });
    this.#ended = new Promise((resolve) => {
      const end = (why: string) => {
        if (this.over) return;
        this.over = true;
        this.windows = [];
        for (const w of this.#waiting.values()) w.reject(new Error(why));
        this.#waiting.clear();
        resolve();
      };
      child.once('error', (e) => end(e.message));
      child.once('close', () => end('Android Desk stopped.'));
    });
    this.#send({ op: 'setup', ...setup });
  }

  #send(message: object): void {
    this.#child.stdin.write(`${JSON.stringify(message)}\n`);
  }

  call<T>(op: string, args: object = {}): Promise<T> {
    if (this.over) return Promise.reject(new Error('Android Desk stopped.'));
    const id = this.#next++;
    return new Promise<T>((resolve, reject) => {
      this.#waiting.set(id, { resolve: resolve as Waiting['resolve'], reject });
      this.#send({ id, op, ...args });
    });
  }

  dark(dark: boolean): void {
    this.#send({ op: 'dark', dark });
  }

  /** Closes the windows and gives the phones their own settings back. */
  async quit(): Promise<void> {
    this.#child.stdin.end();
    await this.#ended;
  }
}
