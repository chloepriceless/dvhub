// Rückfragen (dv-modal.js) brauchen ihre Gestaltung auf jeder Seite, die sie zeigen kann. Ohne sie stehen Text und
// Knöpfe ungestaltet am Ende der Seite, und „Speichern“ scheint nichts zu tun.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

const read = (name) => fs.readFileSync(new URL(`../public/${name}`, import.meta.url), 'utf8');
const pages = fs.readdirSync(new URL('../public/', import.meta.url)).filter((f) => f.endsWith('.html') && read(f).includes('dv-modal.js'));

test('jede Seite mit Rückfragen lädt genau einmal deren Gestaltung', () => {
  assert.ok(pages.includes('index.html') && pages.includes('settings.html'), pages.join(' '));
  const count = Object.fromEntries(pages.map((page) => {
    const sheets = [...read(page).matchAll(/href="\/([\w-]+\.css)/g)].map((m) => m[1]);
    return [page, sheets.filter((css) => /^\.dv-modal-backdrop\s*\{/m.test(read(css))).length];
  }));
  assert.deepEqual(count, Object.fromEntries(pages.map((page) => [page, 1])));
});
