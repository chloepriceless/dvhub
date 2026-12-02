// M30, E4 b (T11): Der 13050-Tageszähler übersteht einen Dienst-Neustart auch bei voller Platte (zweite Ablage in /run).
// Grenze: Ein Neustart der Box bei voller Platte verliert ihn weiter. Durchgesetzt wird das Budget nur bei External EMS.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';

import { createWriteDayMirror } from '../services/inverter/sungrow-forced-guard.js';
import { box, MODE, EMS_MODE } from './helpers/sungrow-m30-rig.js';
import { createSungrowEms } from '../services/inverter/sungrow.js';
import { mockSungrow } from './helpers/sungrow-fixture.js';

const inBox = (name, fn) => test(name, async () => { const b = await box(); try { fs.chmodSync(b.dir.run, 0o750); await fn(b); } finally { delete process.env.DVHUB_READ_ONLY; await b.close(); } });
const disk = (b) => path.join(b.dir.data, 'sungrow_ems_writeday.json');
const left = (inst) => inst.ems.status().modeBudgetLeft;
const today = (b) => new Date(b.c.wall).toDateString();
const KEY = (b) => `127.0.0.1:${b.mb.port}:1`;
const mirror = (b, bootId = b.c.bootId) => createWriteDayMirror({ dataDir: b.dir.data, runDir: b.dir.run, boot: () => ({ bootMs: 1, bootId }) });
const runFile = (b) => path.join(b.dir.run, fs.readdirSync(b.dir.run).find((f) => f.startsWith('writeday-')));

inBox('T11: Platte voll, zwei Moduswechsel, Dienst-Neustart → der Zähler bleibt; ohne /run begänne er bei 20', async (b) => {
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(10_000);
  await b.main.ems.releaseControl('x');
  assert.equal(left(b.main), 18);
  assert.equal(fs.existsSync(disk(b)), false, 'Vorbedingung: nichts auf der Platte');
  assert.equal(left(b.dvhub()), 18, 'nach dem Neustart');
  assert.equal(left(b.dvhub({ runPath: false })), 20, 'Gegenprobe ohne /run (wie vor M30)');
});

for (const [onDisk, inRun, expected] of [[5, 3, 15], [1, 4, 16], [7, null, 13], [null, 6, 14]]) {
  inBox(`T11: Platte ${onDisk ?? 'leer'}, /run ${inRun ?? 'leer'} → der höhere Stand gilt (${20 - expected})`, async (b) => {
    if (onDisk != null) fs.writeFileSync(disk(b), JSON.stringify({ key: today(b), regs: { [MODE]: onDisk } }));
    if (inRun != null) mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: inRun } });
    assert.equal(left(b.dvhub()), expected);
  });
}

for (const [name, spoil] of [
  ['anderer Systemstart (Box-Neustart, bekannte Grenze)', (b) => mirror(b, 'boot-alt').save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 9 } })],
  ['andere Verbindung', (b) => mirror(b).save({ endpointKey: '192.0.2.9:502:1', key: today(b), regs: { [MODE]: 9 } })],
  ['anderer Tag', (b) => mirror(b).save({ endpointKey: KEY(b), key: 'Sat Nov 28 2026', regs: { [MODE]: 9 } })],
  ['unsinnige Werte', (b) => mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: -5, x: 9, [MODE + 1]: 'viel' } })],
  ['Ordner für andere beschreibbar', (b) => { mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 9 } }); fs.chmodSync(b.dir.run, 0o777); }],
  ['Datei ist ein Verweis', (b) => { mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 9 } }); const f = runFile(b); fs.renameSync(f, `${f}.echt`); fs.symlinkSync(`${f}.echt`, f); }],
  ['kaputte Datei', (b) => { mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 9 } }); fs.writeFileSync(runFile(b), '{ "halb'); }],
]) {
  inBox(`T11: /run zählt nicht — ${name}`, async (b) => {
    spoil(b);
    fs.writeFileSync(disk(b), JSON.stringify({ key: today(b), regs: { [MODE]: 2 } }));
    assert.equal(left(b.dvhub()), 18, 'es gilt der Stand auf der Platte');
  });
}

inBox('T11: Platte wieder frei → Zähler wird nach 60 s nachgeschrieben, ohne einen Write ans Gerät; danach nicht erneut', async (b) => {
  b.fail.set(b.dir.data, 'ENOSPC');
  await b.drive(10_000);
  b.fail.clear();
  const writes = b.main.transport.writes.length;
  await b.drive(45_000);
  assert.equal(fs.existsSync(disk(b)), false, 'nicht vor Ablauf von 60 s');
  await b.drive(20_000);
  assert.equal(JSON.parse(fs.readFileSync(disk(b), 'utf8')).regs[MODE], 1);
  assert.equal(b.main.transport.writes.length, writes, 'kein Write ans Gerät');
  fs.rmSync(disk(b));
  await b.drive(130_000);
  assert.equal(fs.existsSync(disk(b)), false, 'gespeichert = keine weitere Wiederholung');
});

inBox('T11: External EMS — Budget bei voller Platte verbraucht, Dienst-Neustart → kein Moduswechsel mehr (ohne /run doch)', async (b) => {
  b.fail.set(b.dir.data, 'ENOSPC');
  mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 20 } });
  const go = async (runPath) => {
    b.image.holding.set(MODE, EMS_MODE.SELF);
    const inst = b.dvhub({ controlMode: 'external', runPath });
    await inst.drive(10_000);
    return inst.transport.writes.filter((w) => w.address === MODE).length;
  };
  assert.equal(await go(true), 0, 'Budget gilt weiter');
  assert.ok(await go(false) > 0, 'Gegenprobe ohne /run (wie vor M30)');
});

inBox('T11: eine Instanz im Lese-Modus schreibt keinen Zähler nach /run; um Mitternacht beginnt er bei 0', async (b) => {
  process.env.DVHUB_READ_ONLY = '1';
  await b.dvhub().drive(20_000);
  delete process.env.DVHUB_READ_ONLY;
  assert.deepEqual(fs.readdirSync(b.dir.run).filter((f) => f.startsWith('writeday-')), []);
  await b.drive(10_000);
  assert.equal(left(b.main), 19);
  b.elapse(24 * 3_600_000);
  assert.equal(left(b.main), 20);
  assert.equal(left(b.dvhub()), 20, 'auch nach einem Neustart zählt der alte Tag nicht');
});

inBox('T11: /run fehlt → wie vor M30, der Regler läuft weiter', async (b) => {
  fs.rmSync(b.dir.run, { recursive: true });
  await b.drive(20_000);
  assert.equal(b.mode(), EMS_MODE.FORCED);
  assert.equal(left(b.dvhub()), 19, 'von der Platte');
});

inBox('Codex d1cda43f P2: aus /run übernommener höherer Stand kommt ohne weiteren Moduswechsel auf die Platte; Lese-Modus schreibt ihn nie', async (b) => {
  fs.writeFileSync(disk(b), JSON.stringify({ key: today(b), regs: { [MODE]: 1 } }));
  mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 20 } });
  const onDisk = () => JSON.parse(fs.readFileSync(disk(b), 'utf8')).regs[MODE];
  process.env.DVHUB_READ_ONLY = '1';
  await b.dvhub({ controlMode: 'external' }).drive(130_000);
  delete process.env.DVHUB_READ_ONLY;
  assert.equal(onDisk(), 1, 'Lese-Modus schreibt den Zähler nicht');
  const inst = b.dvhub({ controlMode: 'external' });
  await inst.drive(130_000);
  assert.equal(inst.transport.writes.filter((w) => w.address === MODE).length, 0, 'Budget verbraucht, kein Moduswechsel');
  assert.equal(onDisk(), 20);
});

inBox('Codex d1cda43f P2: eigene Datei in /run bleibt auch bei umask 0002 lesbar (0600, auch mit Rest einer .tmp-Datei)', async (b) => {
  const old = process.umask(0o002);
  try {
    const rec = { endpointKey: KEY(b), key: today(b), regs: { [MODE]: 7 } };
    assert.equal(mirror(b).save(rec), true);
    fs.writeFileSync(`${runFile(b)}.tmp`, 'Rest', { mode: 0o664 });
    assert.equal(mirror(b).save(rec), true);
    assert.equal(fs.statSync(runFile(b)).mode & 0o777, 0o600);
    assert.deepEqual(mirror(b).load(rec), { [MODE]: 7 });
  } finally { process.umask(old); }
});

// M37 Punkt 3 (Feld 02.12.: Slave mode13050 29, Budget −9): Der Slave hat einen eigenen statePath im selben Ordner und
// las bis hierher die Zählerdatei des Masters (und dessen Spiegel in /run).
inBox('Slave liest und schreibt weder die Zählerdatei des Masters noch ihren Spiegel in /run', async (b) => {
  fs.writeFileSync(disk(b), JSON.stringify({ key: today(b), regs: { [MODE]: 25 } }));
  mirror(b).save({ endpointKey: KEY(b), key: today(b), regs: { [MODE]: 25 } });
  const before = { disk: fs.readFileSync(disk(b), 'utf8'), run: fs.readFileSync(runFile(b), 'utf8') };
  const state = { victron: { errors: {}, fieldUpdatedAt: {} }, ctrl: {} };
  const slave = createSungrowEms({
    state, getCfg: () => b.cfg, transport: mockSungrow(b.image), isSlave: true, statusKey: 'sungrowEmsSlave',
    statePath: path.join(b.dir.data, 'sungrow_ems_slave_state.json'), writeDayMirror: mirror(b),
    now: () => b.c.wall, monoNow: () => b.c.mono,
  });
  const st = slave.status();
  assert.equal(st.writesToday.mode13050, 0, 'Slave beginnt bei 0');
  assert.equal(st.modeBudgetLeft, 20);
  for (let i = 0; i < 15; i += 1) { b.elapse(5_000); await slave.tick(); }
  assert.equal(fs.readFileSync(disk(b), 'utf8'), before.disk, 'Datei des Masters unverändert');
  assert.equal(fs.readFileSync(runFile(b), 'utf8'), before.run, 'Spiegel des Masters unverändert');
  assert.equal(left(b.dvhub()), -5, 'der Master behält seinen Stand (25 Wechsel)');
});
