import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

const SHIM = fileURLToPath(new URL('./test/engine-rust-shim.ts', import.meta.url));

export default defineConfig({
  // MESHDROP_ENGINE=rust: the tests' Engine is the Rust engine (src/rust-engine.ts).
  plugins:
    process.env.MESHDROP_ENGINE === 'rust'
      ? [
          {
            name: 'meshdrop-rust-engine',
            enforce: 'pre',
            resolveId(source: string, importer?: string) {
              if (importer && importer.includes('/test/') && importer !== SHIM && /(^|\/)src\/engine\.ts$/.test(source)) return SHIM;
              return null;
            },
          },
        ]
      : [],
  test: {
    include: ['test/**/*.test.ts'],
    environment: 'node',
  },
});
