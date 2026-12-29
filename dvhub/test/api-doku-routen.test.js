// docs/API.md (29.12.2026): EOSdash wird weder benutzt noch mitgeliefert — die
// Doku darf keine Route dafür versprechen.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';

const doc = fs.readFileSync(new URL('../../docs/API.md', import.meta.url), 'utf8');

test('API-Doku nennt keine EOSdash-Route', () => {
  assert.doesNotMatch(doc, /eosdash/i);
});
