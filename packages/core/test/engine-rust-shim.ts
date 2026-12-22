// With MESHDROP_ENGINE=rust, vitest.config.ts points the tests' imports of src/engine.ts here: the
// same module, with Engine replaced by the Rust engine (CORE_RUST_PLAN.md Phase 6).
export * from '../src/engine.ts';
export { RustEngine as Engine } from '../src/rust-engine.ts';
