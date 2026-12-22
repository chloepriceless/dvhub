// test/support-relay-mixed-versions.test.js — alte und neue Version schreiben
// relay.json gleichzeitig (M31a). Das gibt es nur beim Update (neue Einrichtung
// neben altem DVhub) und beim Rückweg (alte Einrichtung neben neuem DVhub): die
// alte Version kennt die Sperre nicht.
//
// Die alten Schreiber sind Schritt für Schritt aus 6bdbc5c5 nachgebaut. Geprüft
// werden ALLE Reihenfolgen: Die Schritte der alten Version laufen an jeder
// möglichen Stelle zwischen den Dateizugriffen der neuen. Zum Vergleich läuft
// dasselbe mit zwei alten Versionen (heutiges Verhalten).
//
// Zuordnung für den Vergleich: Jeder Schritt der anderen Seite liegt vor (0),
// zwischen (1) oder nach (2) „erstes Lesen“ und „Datei ersetzt“. Verliert die
// neue Version in einer Zuordnung Ports, muss es die alte dort auch tun.
//
// Nicht verglichen wird der ANTEIL der Abläufe mit Verlust: Er hängt nur davon
// ab, wie viele Haltepunkte ein Schreiber hat, nicht davon, wie lange etwas
// dauert. Stattdessen steht unten genau, WANN ein Verlust noch möglich ist:
//   Update:  nur, wenn das alte DVhub genau zwischen der letzten Prüfung und dem
//            Umbenennen ersetzt — und nur, wenn überhaupt etwas zu ändern ist.
//   Rückweg: nur, wenn die alte Einrichtung vor dem Ersetzen liest und danach
//            schreibt. Genau dieselbe Bedingung wie heute; sie hängt nur vom
//            Moment des Ersetzens ab.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { assignRelayFilePorts, ensureRelayFile } from '../services/relay-sidecar.js';

const RELAY = { host: 'support.dvhub.de', port: 47821, user: 'dvhub-support' };
const PORTS = { shellPort: 49120, webPort: 49121 };
const json = (o) => `${JSON.stringify(o, null, 2)}\n`;
const STARTS = {
  'Ports noch 0': json({ ...RELAY, shellPort: 0, webPort: 0 }),
  'alter Host, Ports 0': json({ ...RELAY, host: 'alt.invalid', shellPort: 0, webPort: 0 }),
  'alter Host, frühere Ports': json({ ...RELAY, host: 'alt.invalid', shellPort: 49001, webPort: 49002 }),
  'frühere Ports': json({ ...RELAY, shellPort: 49001, webPort: 49002 }),
  leer: '',
  kaputt: '{"host":"sup',
  fehlt: null,
};

// ── Alte Schreiber (6bdbc5c5), in ihre Dateizugriffe zerlegt ───────────────
const oldRead = (file) => { try { const o = JSON.parse(fs.readFileSync(file, 'utf8')); return (o && typeof o === 'object') ? o : {}; } catch { return {}; } };
/** support-tunnel.js assignRelayPorts: lesen, dann Zwischendatei und umbenennen. */
function oldAssign(file) {
  let side;
  return [
    () => { side = oldRead(file); },
    () => {
      if (Number(side.shellPort) === PORTS.shellPort && Number(side.webPort) === PORTS.webPort) return;
      fs.writeFileSync(`${file}.tmp-alt`, json({ ...side, ...PORTS }));
      fs.renameSync(`${file}.tmp-alt`, file);
    },
  ];
}
/** support-provision.sh / docker-entrypoint.sh: lesen, Datei leeren, hineinschreiben (gleicher Deskriptor). */
function oldProvision(file) {
  let o; let fd;
  return [
    () => { o = oldRead(file); Object.assign(o, RELAY); if (o.shellPort == null) o.shellPort = 0; if (o.webPort == null) o.webPort = 0; },
    () => { fd = fs.openSync(file, 'w'); },
    () => { fs.writeSync(fd, json(o)); fs.closeSync(fd); },
  ];
}

// ── Neue Schreiber: vor jedem wichtigen Dateizugriff ein Haltepunkt ────────
function newOp(run) {
  return (file, pause) => {
    let region = 0;
    const isTarget = (p) => p === file;
    let targetFd = null;
    const fsx = {
      ...fs,
      openSync: (p, ...a) => {
        if (String(p).startsWith(file)) pause(() => region);
        try {
          const fd = fs.openSync(p, ...a);
          if (isTarget(p)) targetFd = fd;
          return fd;
        } catch (e) { if (isTarget(p)) region = Math.max(region, 1); throw e; }
      },
      readFileSync: (fd, ...a) => {
        pause(() => region);
        const out = fs.readFileSync(fd, ...a);
        if (fd === targetFd) region = Math.max(region, 1);
        return out;
      },
      // Nur Haltepunkt: fsync ändert keine Reihenfolge, bremst aber tausende Abläufe
      // (dass es vor dem Umbenennen läuft, prüft support-relay-json.test.js).
      fsyncSync: () => { pause(() => region); },
      lstatSync: (p, ...a) => { if (isTarget(p)) pause(() => region, 'letzte Prüfung'); return fs.lstatSync(p, ...a); },
      renameSync: (a, b) => { pause(() => region, 'Umbenennen'); fs.renameSync(a, b); region = 2; },
      linkSync: (a, b) => { pause(() => region, 'Anlegen'); fs.linkSync(a, b); region = 2; },
    };
    const r = run(file, fsx);
    region = 2;
    pause(() => region);
    return r;
  };
}
const newEnsure = newOp((file, fsImpl) => ensureRelayFile(file, RELAY, { fsImpl }));
const newAssign = newOp((file, fsImpl) => assignRelayFilePorts(file, PORTS, { fsImpl }));
/** Alter Schreiber in derselben Rolle: je ein Haltepunkt vor und nach jedem Schritt. */
const asPrimary = (steps) => (file, pause) => {
  const list = steps(file);
  list.forEach((s, i) => { pause(() => (i === 0 ? 0 : 1)); s(); });
  pause(() => 2);
  return { ok: true };
};

let counter = 0;
/** Ein Ablauf: die Schritte `other` laufen an den Haltepunkten `at` (aufsteigend). */
function runOne(dir, start, primary, other, at) {
  const file = path.join(dir, `relay-${counter += 1}.json`);
  if (start !== null) fs.writeFileSync(file, start);
  const steps = other(file);
  const regions = [];
  const labels = [];
  let next = 0;
  let point = -1;
  const result = primary(file, (region, label = '') => {
    point += 1;
    while (next < steps.length && at[next] === point) { regions.push(region()); labels.push(label); steps[next](); next += 1; }
  });
  const points = point + 1;
  while (next < steps.length) { regions.push(2); labels.push('danach'); steps[next](); next += 1; }
  const text = fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : null;
  const tmp = fs.readdirSync(dir).filter((f) => f !== path.basename(file));
  for (const f of fs.readdirSync(dir)) fs.rmSync(path.join(dir, f));
  return { text, regions: regions.join(''), labels, points, tmp, result };
}
/**
 * Alle Reihenfolgen der n Schritte, ohne feste Obergrenze (auch neue Versuche
 * nach einer Änderung): Je Schritt geht es so lange eine Stelle weiter, bis er
 * erst nach dem Ende der anderen Seite läuft — weiter hinten wäre es dasselbe.
 */
function explore(dir, start, primary, other, n) {
  const out = { runs: 0, lost: new Set(), lostAt: new Set(), lostRuns: 0, bad: [], regions: new Set() };
  const one = (at) => {
    const r = runOne(dir, start, primary, other, at);
    let o = null;
    try { o = JSON.parse(r.text); } catch { /* leer oder kaputt */ }
    out.runs += 1;
    out.regions.add(r.regions);
    if (!o || typeof o !== 'object' || r.tmp.length) out.bad.push({ at, text: r.text, tmp: r.tmp });
    else if (r.result.ok === false) out.bad.push({ at, result: r.result });
    else if (o.shellPort !== PORTS.shellPort || o.webPort !== PORTS.webPort) { out.lost.add(r.regions); out.lostAt.add(r.labels.at(-1)); out.lostRuns += 1; }
    return r.labels;
  };
  const walk = (prefix) => {
    for (let i = prefix.at(-1) ?? 0; ; i += 1) {
      assert.ok(i < 500, 'kein Ende gefunden');
      const at = [...prefix, i];
      const labels = at.length === n ? one(at) : walk(at);
      if (labels[prefix.length] === 'danach') return labels;
    }
  };
  walk([]);
  return out;
}

for (const [scenario, fresh, old, otherSteps, n, onlyAt] of [
  ['Update: neue Einrichtung neben altem DVhub (Ports vom Portal)', newEnsure, asPrimary(oldProvision), oldAssign, 2, ['Umbenennen']],
  ['Rückweg: neues DVhub (Ports vom Portal) neben alter Einrichtung', newAssign, asPrimary(oldAssign), oldProvision, 3, null],
]) {
  for (const [name, start] of Object.entries(STARTS)) {
    // Rückweg: Das neue DVhub schreibt hier immer. „alter Host …“ und „kaputt“ laufen
    // Schritt für Schritt gleich ab wie „Ports noch 0“ und „leer“ (Laufzeit).
    if (n === 3 && (name.startsWith('alter Host') || name === 'kaputt')) continue;
    test(`${scenario}, vorher „${name}“: nie leer oder kaputt, Ports nie öfter verloren als heute`, () => {
      const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-mix-'));
      try {
        const now = explore(dir, start, fresh, otherSteps, n);
        const before = explore(dir, start, old, otherSteps, n);
        assert.deepEqual(now.bad, [], 'am Ende leer, kaputt, Zwischendatei oder abgelehnt');
        // Mindestens 10: so viele gibt es, wenn die neue Einrichtung nichts schreiben muss.
        assert.ok(now.runs >= 10, `nur ${now.runs} Reihenfolgen`);
        // Beide Richtungen kommen vor: die andere Seite schreibt ganz zuerst und ganz zuletzt.
        for (const r of ['0'.repeat(n), '2'.repeat(n)]) assert.ok(now.regions.has(r), `Reihenfolge ${r} fehlt`);
        for (const r of now.lost) assert.ok(before.lost.has(r), `neu verloren in ${r}, heute nicht (heute: ${[...before.lost]})`);
        if (onlyAt) {
          for (const at of now.lostAt) assert.ok(onlyAt.includes(at), `Verlust auch bei „${at}“`);
        } else {
          // 022/122: vor dem Ersetzen gelesen, danach geleert und geschrieben — wie heute.
          assert.deepEqual([...now.lost].sort(), [...before.lost].sort());
          assert.ok([...now.lost].every((r) => r[0] !== '2' && r.slice(1) === '22'), [...now.lost].join());
        }
      } finally { fs.rmSync(dir, { recursive: true, force: true }); }
    });
  }
}

test('Update, Datei in Ordnung: die neue Einrichtung schreibt nicht und kann keine Ports verlieren (heute schon)', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-mix-'));
  try {
    for (const start of [STARTS['Ports noch 0'], STARTS['frühere Ports'], STARTS.fehlt]) {
      assert.equal(explore(dir, start, newEnsure, oldAssign, 2).lostRuns, 0);
      assert.ok(explore(dir, start, asPrimary(oldProvision), oldAssign, 2).lostRuns > 0, 'Gegenprobe: alt gegen alt verliert Ports');
    }
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});
