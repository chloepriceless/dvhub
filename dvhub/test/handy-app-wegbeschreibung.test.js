// Issue #56: Die Apps beschreiben den Weg zur Kopplung. Er muss zur
// Weboberfläche passen: Einstellungen → Reiter „Freigaben“ → „Handy-App“,
// dort erst „Handy-App erlauben“ einschalten und speichern.

import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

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

/** Alle Quelltexte der Apps (ohne Kommentarzeilen), Kotlin-Verkettungen zusammengesetzt. */
function appSources() {
  const out = [];
  const walk = (dir) => {
    for (const e of readdirSync(new URL(`../../${dir}/`, import.meta.url), { withFileTypes: true })) {
      if (e.isDirectory()) { if (!['build', '.build', 'test', 'androidTest', 'Tests'].includes(e.name)) walk(`${dir}/${e.name}`); } else if (/\.(swift|kt)$/.test(e.name)) {
        out.push([`${dir}/${e.name}`, join(read(`${dir}/${e.name}`).replace(/^\s*\/\/.*$/gm, ''))]);
      }
    }
  };
  walk('ios');
  walk('android');
  return out;
}

test('#56: jeder App-Text nennt den ganzen Weg zur Karte „Handy-App“', () => {
  const kurz = [];
  for (const [file, src] of appSources()) {
    for (const m of src.matchAll(/„Handy-App“/g)) {
      if (!/Einstellungen → (Reiter „Freigaben“|Freigaben) → $/.test(src.slice(0, m.index))) kurz.push(`${file}: ${src.slice(m.index - 40, m.index + 11)}`);
    }
    for (const m of src.matchAll(/"Die Handy-App ist in DVhub ausgeschaltet\.[^"]*"/g)) {
      if (!m[0].includes('Einstellungen → Freigaben → „Handy-App“')) kurz.push(`${file}: ${m[0]}`);
    }
  }
  assert.deepEqual(kurz, []);
});

test('#56: die iOS-Texte stehen mit englischer Fassung im Katalog', () => {
  const catalogs = ['ios/DVhubApp/Shared', 'ios/DVhubLink/Sources/DVhubLink/Resources']
    .map((d) => JSON.parse(read(`${d}/Localizable.xcstrings`)).strings);
  let seen = 0;
  for (const [file, src] of appSources().filter(([f]) => f.startsWith('ios/'))) {
    for (const m of src.matchAll(/"([^"\n]*„Handy-App“[^"\n]*)"/g)) {
      seen += 1;
      assert.ok(catalogs.some((c) => c[m[1]]?.localizations?.en?.stringUnit?.value), `${file}: ${m[1]}`);
      // Jede englische Fassung, in beiden Katalogen, nennt die Reiter so, wie sie in der Weboberfläche heißen.
      for (const c of catalogs.filter((c) => c[m[1]])) {
        const en = c[m[1]].localizations?.en?.stringUnit?.value ?? '';
        if (m[1].includes('Einstellungen →')) assert.match(en, /“Freigaben”.*Handy-App/, `${file}: ${en}`);
      }
    }
  }
  assert.ok(seen >= 6, `nur ${seen} Texte gefunden`);
});

test('#56: die Web-Karte nennt iPhone und Android', () => {
  const card = settings.slice(settings.indexOf('>Handy-App<'), settings.indexOf('mobileLinkEnabled'));
  assert.match(card, /iPhone/);
  assert.match(card, /Android/);
});
