// Issue #56: Die Apps beschreiben den Weg zur Kopplung. Er muss zur
// Weboberfläche passen: Einstellungen → Reiter „Freigaben“ → „Handy-App“,
// dort erst „Handy-App erlauben“ einschalten und speichern.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (p) => readFileSync(new URL(`../../${p}`, import.meta.url), 'utf8');
const settings = read('dvhub/public/settings.html');

/** Zusammengesetzte Kotlin-Zeichenketten ("a " + "b") zu einer. */
const join = (s) => s.replace(/"\s*\+\s*"/g, '');
const TEXT = /"(Öffne in der DVhub-Oberfläche[^\n]*?QR-Code\.)"/;

test('#56: Reiter, Schalter und Knopf heißen in der Oberfläche wirklich so', () => {
  assert.match(settings, /data-tab="shares"[^>]*>(<span[^>]*>[^<]*<\/span>)?Freigaben</);
  for (const name of ['>Handy-App<', '>Handy-App erlauben<', '>Handy koppeln<', '>Einstellungen speichern<']) {
    assert.ok(settings.includes(name), name);
  }
});

test('#56: iPhone- und Android-App nennen denselben, richtigen Weg', () => {
  const ios = TEXT.exec(read('ios/DVhubApp/DVhubApp/Views/PairView.swift'))?.[1];
  const android = TEXT.exec(join(read('android/app/src/main/kotlin/capital/bikinibottom/dvhub/ui/pair/PairScreen.kt')))?.[1];
  assert.ok(ios, 'iOS-Text');
  assert.equal(android, ios);
  assert.match(ios, /Einstellungen → Reiter „Freigaben“ → „Handy-App“.*„Handy-App erlauben“ ein und speichere.*„Handy koppeln“/);
  const catalog = JSON.parse(read('ios/DVhubApp/Shared/Localizable.xcstrings'));
  const en = catalog.strings[ios]?.localizations?.en?.stringUnit?.value;
  assert.match(en || '', /Freigaben.*Handy-App erlauben.*Handy koppeln/);
});
