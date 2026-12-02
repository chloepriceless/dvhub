// Darstellung der Einstellungen nach dem Zusammenführen von 1.0.10
// (Screenshots .planning/screenshots/r110, 05.11.2026):
// - Die Auswahl „EOS Generationen“ (Zahlenfeld mit Vorgaben, settings.js
//   withNumberPresets) war auf 280 px gekappt und rechtsbündig, während alle
//   anderen Auswahlfelder der Karte die volle Breite nutzen. Grund: die Regel
//   `.settings-aurora .config-select { max-width: 280px }` greift, die Aufhebung
//   für Felder in einer Zeile (`.config-row:has(> .config-select) > …`) aber
//   nicht, weil Auswahl und Zahlenfeld in `.config-preset` stecken.
// - Lizenz-Bereich auf 390 px: „Jetzt prüfen“, „An diese Box binden“,
//   „Lizenz entfernen“ und der Bestell-Link standen in einer Zeile ohne
//   Umbruch — „An diese Box binden“ brach in vier Zeilen, der Link in eine
//   schmale Spalte.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const pub = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'public');
const read = (f) => fs.readFileSync(path.join(pub, f), 'utf8');

function rulesFor(css, selectorPart) {
  const out = [];
  const re = /([^{}]+)\{([^{}]*)\}/g;
  let m;
  while ((m = re.exec(css))) {
    if (m[1].includes(selectorPart)) out.push({ selector: m[1].trim(), body: m[2] });
  }
  return out;
}

test('EOS-Generationen: Auswahl und Zahlenfeld mit Vorgaben nutzen die volle Breite', () => {
  const css = read('settings-redesign.css');
  const rules = rulesFor(css, '.config-preset >');
  const sel = rules.find((r) => /\.settings-aurora\s+\.config-preset\s*>\s*\.config-select/.test(r.selector));
  assert.ok(sel, 'Regel `.settings-aurora .config-preset > .config-select` fehlt');
  assert.match(sel.body, /max-width:\s*none/);
  assert.match(sel.body, /width:\s*100%/);
  assert.match(sel.selector, /\.settings-aurora\s+\.config-preset\s*>\s*\.config-input/,
    'das Zahlenfeld („Eigener Wert …“) braucht dieselbe Breite');
  assert.match(sel.body, /text-align:\s*left/);
});

test('Lizenz-Bereich: Knöpfe und Bestell-Link dürfen umbrechen (390 px)', () => {
  const css = read('settings.css');
  const rules = rulesFor(css, '.license-actions');
  assert.ok(rules.some((r) => /flex-wrap:\s*wrap/.test(r.body)), '`.license-actions` ohne flex-wrap: wrap');
});

test('Dachflächen: Überschriften und Werte stehen in denselben festen Spalten (#35)', () => {
  const css = read('settings.css');
  const grid = rulesFor(css, '.sa-grid-strings-row').find((r) => /grid-template-columns/.test(r.body));
  assert.match(grid.selector, /\.sa-grid-strings\s*,/, 'Überschrift und Zeile teilen sich eine Regel');
  const spalten = /grid-template-columns:\s*([^;]+);/.exec(grid.body)[1].trim();
  // Zwei getrennte Raster: „auto“ wäre in der leeren Kopfspalte 0 px, neben dem X-Knopf aber rund 41 px breit.
  assert.doesNotMatch(spalten, /auto/);
  const px = [...spalten.matchAll(/(\d+)px/g)].map((m) => Number(m[1]));
  assert.equal(px.length, 4);
  const feld = rulesFor(css, '.config-input[type="number"]').find((r) => /min-width/.test(r.body));
  const min = Number(/min-width:\s*(\d+)px/.exec(feld.body)[1]);
  for (const breite of px.slice(0, 3)) assert.ok(breite >= min, `Spalte ${breite} px, Zahlenfeld mindestens ${min} px`);
  const eingabe = rulesFor(css, '.sa-grid-strings-row > .config-input').find((r) => /width:\s*100%/.test(r.body));
  assert.ok(eingabe, 'Eingaben füllen ihre Spalte aus');
  assert.match(eingabe.body, /max-width:\s*none/);
  // Bei 601 px blieben für den Namen neben dem Menü 0 px: bis 800 px zweizeilig.
  const schmal = /@media \(max-width: 800px\) \{\s*\.settings-aurora \.sa-grid-strings-row \{[^}]*1fr 1fr 1fr auto/;
  assert.match(css, schmal);
});

test('geänderte Stylesheets tragen einen neuen Cache-Schlüssel', () => {
  const html = read('settings.html');
  // Format YYYYMMDD-slug (CONTRIBUTING.md) statt festem Datum — sonst wird der Test bei jedem
  // Anheben rot (19.11.2026: settings.css für den PV-Provider-Inspektor angehoben).
  assert.match(html, /\/settings\.css\?v=20\d{6}-[a-z0-9-]+"/);
  assert.match(html, /\/settings-redesign\.css\?v=20\d{6}-[a-z0-9-]+"/); // M34: angehoben (Inbetriebnahme neben Gesamt kWp)
});
