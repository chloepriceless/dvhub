// tools/parity/test/compare.test.mjs — Vergleicher, Toleranzregeln und Verfälscher der Vergleichsbank.
//   /opt/homebrew/opt/node@22/bin/node --test tools/parity/test/
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { compareJson, compareResponses, compileRules, matchPath, parsePattern, nurZeitImText, normalize } from '../lib/compare.mjs';
import { mutateJson } from '../vorher-rot.mjs';
import { paketFuer, paketAus, assertLoopback, loadRoutes } from '../bank.mjs';

const HERE = import.meta.dirname;
const rules = (regeln = [], standard = {}) => compileRules({ standard, regeln });
const json = (status, v, extra = {}) => ({ status, headers: { 'content-type': 'application/json; charset=utf-8', ...extra }, body: Buffer.from(JSON.stringify(v)) });
const text = (status, s, ct = 'text/plain; charset=utf-8') => ({ status, headers: { 'content-type': ct }, body: Buffer.from(s) });
const cmp = (a, b, regeln = [], route = 'GET /api/x') => compareResponses(json(200, a), json(200, b), rules(regeln), route);

test('Pfadmuster: *, **, Glob im Segment', () => {
  assert.ok(matchPath(parsePattern('a.b'), ['a', 'b']));
  assert.ok(!matchPath(parsePattern('a.b'), ['a', 'c']));
  assert.ok(matchPath(parsePattern('a.*.c'), ['a', '3', 'c']));
  assert.ok(matchPath(parsePattern('**.uiToken'), ['uiToken']));
  assert.ok(matchPath(parsePattern('**.uiToken'), ['x', 'y', 'uiToken']));
  assert.ok(matchPath(parsePattern('ctrl.*At'), ['ctrl', 'updatedAt']));
  assert.ok(!matchPath(parsePattern('ctrl.*At'), ['ctrl', 'updated']));
  assert.ok(!matchPath(parsePattern('a.*'), ['a']));
});

test('gleiche Antworten sind gleich, Schlüsselreihenfolge zählt nicht', () => {
  assert.equal(cmp({ a: 1, b: [1, { c: 'x' }] }, { b: [1, { c: 'x' }], a: 1 }).urteil, 'gleich');
});

test('jede Wertänderung ist eine Abweichung', () => {
  for (const [a, b] of [[{ v: 1 }, { v: 2 }], [{ v: 'x' }, { v: 'y' }], [{ v: true }, { v: false }], [{ v: null }, { v: 0 }], [{ v: 1 }, { v: '1' }], [{ v: [1] }, { v: [1, 2] }], [{ v: {} }, { v: [] }]]) {
    assert.equal(cmp(a, b).urteil, 'abweichend', JSON.stringify([a, b]));
  }
});

test('fehlender Schlüssel ≠ null', () => {
  const r = cmp({ v: null, w: 1 }, { w: 1 });
  assert.equal(r.urteil, 'abweichend');
  assert.equal(r.unterschiede[0].art, 'fehlt-in-b');
  assert.equal(cmp({ w: 1 }, { v: 1, w: 1 }).unterschiede[0].art, 'fehlt-in-a');
});

test('abs/rel/typ/muster/menge/ignorieren', () => {
  assert.equal(cmp({ e: 10 }, { e: 11.5 }, [{ route: '*', pfad: 'e', art: 'abs', wert: 2, grund: 't' }]).urteil, 'toleriert');
  assert.equal(cmp({ e: 10 }, { e: 12.5 }, [{ route: '*', pfad: 'e', art: 'abs', wert: 2, grund: 't' }]).urteil, 'abweichend');
  assert.equal(cmp({ e: 100 }, { e: 100.5 }, [{ route: '*', pfad: 'e', art: 'rel', wert: 0.01, grund: 't' }]).urteil, 'toleriert');
  assert.equal(cmp({ e: 100 }, { e: 102 }, [{ route: '*', pfad: 'e', art: 'rel', wert: 0.01, grund: 't' }]).urteil, 'abweichend');
  assert.equal(cmp({ p: 1 }, { p: 2 }, [{ route: '*', pfad: 'p', art: 'typ', grund: 't' }]).urteil, 'toleriert');
  assert.equal(cmp({ p: 1 }, { p: '2' }, [{ route: '*', pfad: 'p', art: 'typ', grund: 't' }]).urteil, 'abweichend');
  const hex = [{ route: '*', pfad: '**.uiToken', art: 'muster', muster: '^[0-9a-f]{4}$', grund: 't' }];
  assert.equal(cmp({ x: { uiToken: 'ab12' } }, { x: { uiToken: 'cd34' } }, hex).urteil, 'toleriert');
  assert.equal(cmp({ x: { uiToken: 'ab12' } }, { x: { uiToken: 'XYZ!' } }, hex).urteil, 'abweichend');
  assert.equal(cmp({ s: [1, 2, 3] }, { s: [3, 1, 2] }, [{ route: '*', pfad: 's', art: 'menge', grund: 't' }]).urteil, 'gleich');
  assert.equal(cmp({ s: [1, 2, 3] }, { s: [3, 1, 2] }).urteil, 'abweichend');
  assert.equal(cmp({ i: 1, j: 1 }, { i: 2, j: 1 }, [{ route: '*', pfad: 'i', art: 'ignorieren', grund: 't' }]).urteil, 'gleich');
  assert.equal(cmp({ j: 1 }, { i: 2, j: 1 }, [{ route: '*', pfad: 'i', art: 'ignorieren', grund: 't' }]).urteil, 'gleich');
});

test('Regel gilt nur für ihre Route', () => {
  const r = [{ route: 'GET /api/a', pfad: 'v', art: 'ignorieren', grund: 't' }];
  assert.equal(cmp({ v: 1 }, { v: 2 }, r, 'GET /api/a').urteil, 'gleich');
  assert.equal(cmp({ v: 1 }, { v: 2 }, r, 'GET /api/b').urteil, 'abweichend');
  const g = [{ route: 'GET /api/log*', pfad: 'v', art: 'ignorieren', grund: 't' }];
  assert.equal(cmp({ v: 1 }, { v: 2 }, g, 'GET /api/log/dv-signals').urteil, 'gleich');
});

test('Zeit: Epoch-ms und ISO im Fenster toleriert, außerhalb rot, streng schaltet ab', () => {
  const t = 1796741417261;
  assert.equal(cmp({ now: t }, { now: t + 500 }).urteil, 'toleriert');
  assert.equal(cmp({ now: t }, { now: t + 900_000 }).urteil, 'abweichend', '15 min daneben ist ein Fehler');
  assert.equal(cmp({ at: '2026-12-08T14:00:00.000Z' }, { at: '2026-12-08T14:00:01.000Z' }).urteil, 'toleriert');
  assert.equal(cmp({ at: '2026-12-08T14:00:00.000Z' }, { at: '2026-12-08T15:00:00.000Z' }).urteil, 'abweichend');
  assert.equal(cmp({ slot: { ts: t } }, { slot: { ts: t + 1 } }, [{ route: '*', pfad: 'slot', art: 'streng', grund: 't' }]).urteil, 'abweichend');
  assert.equal(cmp({ v: 5 }, { v: 6 }).urteil, 'abweichend', 'kleine Zahlen sind keine Zeit');
});

test('Zeit im Text: nur eingebettete Zeitstempel verschieden', () => {
  assert.ok(nurZeitImText('letztes Update 2026-12-08T14:59:03.735Z', 'letztes Update 2026-12-08T14:59:03.777Z', 120_000));
  assert.ok(!nurZeitImText('letztes Update 2026-12-08T14:59:03.735Z', 'erstes Update 2026-12-08T14:59:03.777Z', 120_000));
  assert.ok(!nurZeitImText('a 2026-12-08T14:59:03Z', 'a 2026-12-08T18:59:03Z', 120_000));
  assert.ok(nurZeitImText('timestamp=1796741956784', 'timestamp=1796741956785', 120_000));
  assert.ok(!nurZeitImText('wert=5', 'wert=6', 120_000));
  assert.equal(cmp({ d: 'DB, letztes Schreiben 2026-12-08T14:58:58.676Z' }, { d: 'DB, letztes Schreiben 2026-12-08T14:58:58.716Z' }).urteil, 'toleriert');
});

test('Status, Kopfzeilen, Text und Bytes', () => {
  const c = rules([], { kopfzeilen: ['content-type', 'cache-control'] });
  assert.equal(compareResponses(json(200, {}), json(404, {}), c, 'GET /x').urteil, 'abweichend');
  assert.equal(compareResponses(json(200, {}, { 'cache-control': 'no-store' }), json(200, {}), c, 'GET /x').urteil, 'abweichend');
  assert.equal(compareResponses(text(200, 'a\nb'), text(200, 'a\nb'), c, 'GET /x').urteil, 'gleich');
  const r = compareResponses(text(200, 'a\nb\nc'), text(200, 'a\nX\nc'), c, 'GET /x');
  assert.equal(r.urteil, 'abweichend');
  assert.equal(r.unterschiede[0].pfad, '$text:Zeile 2');
  const bin = (b) => ({ status: 200, headers: { 'content-type': 'application/octet-stream' }, body: Buffer.from(b) });
  assert.equal(compareResponses(bin([1, 2, 3]), bin([1, 2, 4]), c, 'GET /x').urteil, 'abweichend');
  assert.equal(compareResponses(bin([1, 2, 3]), bin([1, 2, 3]), c, 'GET /x').urteil, 'gleich');
  const ers = rules([{ route: '*', pfad: '$text', art: 'text-ersetzen', muster: '(?<=^cpu ).*$', flags: 'gm', grund: 't' }]);
  assert.equal(compareResponses(text(200, 'cpu 1.5\nx 1'), text(200, 'cpu 2.5\nx 1'), ers, 'GET /m').urteil, 'toleriert');
  assert.equal(compareResponses(text(200, 'cpu 1.5\nx 1'), text(200, 'cpu 2.5\nx 2'), ers, 'GET /m').urteil, 'abweichend');
  const weg = rules([{ route: '*', pfad: '$text', art: 'text-ersetzen', muster: '^gc\\{[^\\n]*\\n', flags: 'gm', ersatz: '', grund: 't' }]);
  assert.equal(compareResponses(text(200, 'gc{k=a} 1\ngc{k=b} 2\nx 1'), text(200, 'gc{k=a} 3\nx 1'), weg, 'GET /m').urteil, 'toleriert');
  assert.equal(compareResponses(text(200, 'gc{k=a} 1\nx 1'), text(200, 'gc{k=a} 3\nx 2'), weg, 'GET /m').urteil, 'abweichend');
  const zm = rules([{ route: '*', pfad: '$text', art: 'zeilen-menge', grund: 't' }]);
  assert.equal(compareResponses(text(200, 'a 1\nb 2'), text(200, 'b 2\na 1'), zm, 'GET /m').urteil, 'toleriert');
  assert.equal(compareResponses(text(200, 'a 1\nb 2'), text(200, 'b 2\na 2'), zm, 'GET /m').urteil, 'abweichend');
  assert.equal(compareResponses(text(200, 'a 1\nb 2'), text(200, 'a 1'), zm, 'GET /m').urteil, 'abweichend');
});

test('Normalisierung ersetzt instanzeigene Zeichenketten nur in Text/JSON', () => {
  const a = normalize(json(200, { p: '/tmp/A/etc/config.json' }), [['/tmp/A', '<RIG>']]);
  const b = normalize(json(200, { p: '/tmp/B/etc/config.json' }), [['/tmp/B', '<RIG>']]);
  assert.equal(compareResponses(a, b, rules(), 'GET /x').urteil, 'gleich');
  const bin = { status: 200, headers: { 'content-type': 'application/octet-stream' }, body: Buffer.from('/tmp/A') };
  assert.equal(normalize(bin, [['/tmp/A', 'X']]).body.toString(), '/tmp/A');
});

test('Regeln ohne grund oder mit unbekannter art werden abgelehnt', () => {
  assert.throws(() => rules([{ route: '*', pfad: 'x', art: 'ignorieren' }]), /grund/);
  assert.throws(() => rules([{ route: '*', pfad: 'x', art: 'egal', grund: 't' }]), /art/);
});

test('toleranzen.json ist gültig, jede Regel begründet', () => {
  const doc = JSON.parse(fs.readFileSync(path.join(HERE, '..', 'toleranzen.json'), 'utf8'));
  const c = compileRules(doc);
  assert.ok(c.regeln.length > 0);
  for (const r of doc.regeln) assert.ok(r.grund.length >= 8, JSON.stringify(r));
});

test('Verfälscher ändert genau eine Stelle und meldet den Pfad', () => {
  const base = () => ({ a: { n: 5, s: 'x', b: true, arr: [1, 2] }, z: 1 });
  let d = base(); assert.equal(mutateJson(d, 'zahl'), 'a.n'); assert.equal(d.a.n, 1005);
  d = base(); assert.equal(mutateJson(d, 'typ'), 'a.n'); assert.equal(d.a.n, '5');
  d = base(); assert.equal(mutateJson(d, 'null'), 'a.n'); assert.equal(d.a.n, null);
  d = base(); assert.equal(mutateJson(d, 'bool'), 'a.b'); assert.equal(d.a.b, false);
  d = base(); assert.equal(mutateJson(d, 'laenge'), 'a.arr'); assert.deepEqual(d.a.arr, [1]);
  d = base(); assert.equal(mutateJson(d, 'schluessel-weg'), 'a'); assert.deepEqual(Object.keys(d), ['z']);
  assert.equal(mutateJson({ s: 'x' }, 'zahl'), null);
  // Jede Verfälschung macht die Bank rot (ohne Regeln).
  for (const art of ['zahl', 'typ', 'null', 'bool', 'laenge', 'schluessel-weg']) {
    const v = base();
    mutateJson(v, art);
    assert.equal(cmp(base(), v).urteil, 'abweichend', art);
  }
});

test('Paket-Zuordnung nach BAUPLAN §3.3', () => {
  assert.equal(paketFuer('/api/history/summary'), 'P12');
  assert.equal(paketFuer('/api/integrations/health'), 'P15');
  assert.equal(paketFuer('/api/integration/loxone'), 'P15');
  assert.equal(paketFuer('/api/forecast/inspector/eos'), 'P09');
  assert.equal(paketFuer('/api/forecast'), 'P13');
  assert.equal(paketFuer('/api/eventsx'), '?');
  assert.equal(paketFuer('/family.html'), 'P17');
  assert.equal(paketFuer('/app.js', true), 'P15');
});

test('Bank fragt nur Loopback an', () => {
  assertLoopback('http://127.0.0.1:19411');
  assertLoopback('http://localhost:1');
  assertLoopback('http://[::1]:1');
  assert.throws(() => assertLoopback('http://192.0.2.60:8080'), /Loopback/);
  assert.throws(() => assertLoopback('http://dvhub.local'), /Loopback/);
});

test('Routenliste enthält keine Platzhalter und keine Ausnahmen', () => {
  const { pfade } = loadRoutes();
  assert.ok(pfade.length > 100);
  const aus = JSON.parse(fs.readFileSync(path.join(HERE, '..', 'ausnahmen.json'), 'utf8')).get.map((a) => a.pfad);
  for (const p of pfade) {
    assert.ok(!/[:*{$]/.test(p), p);
    assert.ok(!aus.includes(p), `Ausnahme ${p} in der Liste`);
  }
});

test('Routenquelle: schema/routes.json zuerst, Ausnahmen aus jeder Quelle, Paket aus dem Schema', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'parity-routen-'));
  const f = path.join(dir, 'routes.json');
  fs.writeFileSync(f, JSON.stringify({ format: 'dvhub.routes/1', routes: [
    { method: 'GET', path: '/api/status', match: 'exact', package: 'P15' },
    { method: 'GET', path: '/api/meter/scan', match: 'exact', package: 'P08' },
    { method: 'POST', path: '/api/schedule/rules', match: 'exact', package: 'P10' },
    { method: 'GET', path: '/api/devices/', match: 'prefix', package: 'P08' },
    { method: 'GET', path: '/api/battery/grid-share', match: 'exact', package: 'P04' },
  ] }));
  const r = loadRoutes(f);
  assert.deepEqual(r.pfade, ['/api/battery/grid-share', '/api/status']);
  assert.equal(paketAus(r, '/api/battery/grid-share'), 'P04', 'Schema schlägt Präfixliste');
  assert.equal(paketAus(r, '/api/devices/x1'), 'P08', 'Präfix-Route');
  assert.equal(paketAus(r, '/api/history/summary'), 'P12', 'Rückfall Präfixliste');
  fs.rmSync(dir, { recursive: true });
});
