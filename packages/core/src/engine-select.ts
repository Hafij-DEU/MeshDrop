// Picks the engine for the app and the CLI (CORE_RUST_PLAN.md Phase 6, the switch).
// The Rust core (rust-engine.ts, the Node-API addon) is the default. MESHDROP_ENGINE=ts runs the
// TypeScript engine (engine.ts) instead, and so does a build without the addon (Windows for now).
// Both have the same methods, getters and 'event' events, and share the same files on disk.
import { Engine, type EngineOptions } from './engine.ts';
import { RustEngine, rustCoreAvailable } from './rust-engine.ts';

export type EngineKind = 'ts' | 'rust';

/** The engine this process runs: `MESHDROP_ENGINE=ts` or `rust`, else Rust when its core loads here. */
export function engineKind(env: NodeJS.ProcessEnv = process.env): EngineKind {
  if (env.MESHDROP_ENGINE === 'ts') return 'ts';
  if (env.MESHDROP_ENGINE === 'rust') return 'rust';
  return rustCoreAvailable() ? 'rust' : 'ts';
}

/**
 * Creates the engine `kind` names. The Rust engine is typed as `Engine`: it has every public
 * member (checked below), and callers never reach into TypeScript-only internals.
 */
export async function createEngine(opts: EngineOptions = {}, kind: EngineKind = engineKind()): Promise<Engine> {
  if (kind === 'rust') return (await RustEngine.create(opts)) as unknown as Engine;
  return Engine.create(opts);
}

// Compile-time check: a public member of Engine that RustEngine lacks fails the build here.
// `watch` is the TypeScript engine's room table; callers use watchList() instead.
type Missing = Exclude<keyof Engine, keyof RustEngine | 'watch'>;
const noneMissing: [Missing] extends [never] ? true : Missing = true;
void noneMissing;
