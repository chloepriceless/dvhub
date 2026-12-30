// test/portal-trennen-meldung.test.js — „Portal-Kopplung getrennt“ steht nur da, wenn die Box es bestätigt (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const src = fs.readFileSync(new URL('../public/tools.js', import.meta.url), 'utf8');
const from = src.indexOf('async function disconnectPortal()');
const run = (apiFetch) => {
  const box = { apiFetch };
  vm.runInNewContext(`${src.slice(from, src.indexOf('\n}\n', from) + 3)}\nthis.run = disconnectPortal;`, box);
  return box.run();
};
const answer = (status, body) => async () => ({ ok: status < 400, status, json: async () => body });

test('bestätigt: getrennt', async () => {
  assert.equal(await run(answer(200, { ok: true })), 'Portal-Kopplung getrennt.');
});

test('Fehler der Box, fehlendes Token oder kein Netz: nie „getrennt.“, sondern der Grund', async () => {
  for (const [fetch, why] of [
    [answer(500, { ok: false }), /HTTP 500/], [answer(200, {}), /HTTP 200/], [answer(200, null), /HTTP 200/], [answer(401, { ok: false, error: 'token_required' }), /token_required/],
    [async () => { throw new TypeError('Failed to fetch'); }, /keine Antwort von der DVhub-Box/],
  ]) {
    const text = await run(fetch);
    assert.match(text, /^Trennen nicht bestätigt/);
    assert.match(text, why);
  }
});

test('der Knopf zeigt genau diesen Satz', () => {
  assert.match(src, /setText\('installerPortalResult', await disconnectPortal\(\)\)/);
  assert.equal(src.split('Portal-Kopplung getrennt.').length, 2);
});
