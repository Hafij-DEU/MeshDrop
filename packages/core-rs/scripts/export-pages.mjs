// Writes the browser pages of packages/core (guest, room, internet link, watch party) to pages/,
// where the Rust core embeds them with include_str!. Run after changing a page:
//   node scripts/export-pages.mjs
// test/rust-guest.test.ts checks that the embedded copies equal the TypeScript ones.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';

const src = new URL('../../core/src/', import.meta.url);
// The page modules import nothing: each is transpiled on its own and loaded from a data: URL.
const ts = createRequire(new URL('../../core/package.json', import.meta.url))('typescript');
const load = async (file) => {
  const js = ts.transpileModule(readFileSync(new URL(file, src), 'utf8'), { compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 } }).outputText;
  return import(`data:text/javascript;base64,${Buffer.from(js).toString('base64')}`);
};
const out = new URL('../pages/', import.meta.url);
const pages = { guest: ['guest/page.ts', 'GUEST_PAGE'], room: ['guest/room-page.ts', 'ROOM_PAGE'], link: ['links/page.ts', 'LINK_PAGE'], watch: ['watch/page.ts', 'WATCH_PAGE'] };
mkdirSync(out, { recursive: true });
for (const [name, [file, exp]] of Object.entries(pages)) {
  const page = (await load(file))[exp];
  for (const part of ['html', 'js', 'css']) {
    if (typeof page[part] !== 'string') throw new Error(`${exp}.${part} is not a string`);
    writeFileSync(new URL(`${name}.${part}`, out), page[part]);
  }
}
console.log('pages written to', out.pathname);
