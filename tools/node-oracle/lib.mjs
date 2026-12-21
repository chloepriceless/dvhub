// Gemeinsame Hilfen des Node-Orakels: Referenz-Pfad, feste Uhr, Pfade im Repo.
//
// Die Referenz (Node-DVhub) wird NUR gelesen: Module per import(), keine Datei darin
// wird angelegt oder geändert. Arbeitsdateien liegen in einem Temp-Verzeichnis.

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

export const HERE = path.dirname(fileURLToPath(import.meta.url));
export const REPO = path.resolve(HERE, '../..');

// DVHUB_NODE_REF ist Pflicht (Abgleich 20.11. §1.2): früher fiel das Werkzeug ohne Angabe auf einen festen
// Ordner zurück, der inzwischen auf einem anderen Stand steht. Golden-Dateien wären dann still gegen eine
// falsche Referenz entstanden. Gemeint ist der Ordner `dvhub/` eines Worktrees auf der gepinnten Ref.
function requireRef() {
  const raw = process.env.DVHUB_NODE_REF;
  if (!raw) {
    throw new Error('DVHUB_NODE_REF fehlt: Pfad zum Ordner dvhub/ eines Node-Worktrees auf der gepinnten Ref '
      + '(siehe testdata/hersteller/PIN.txt), z. B. git -C ~/Projects/DVhub worktree add --detach $TMPDIR/ref <commit>');
  }
  const ref = path.resolve(raw);
  if (!fs.existsSync(path.join(ref, 'config-model.js'))) {
    throw new Error(`DVHUB_NODE_REF zeigt nicht auf einen dvhub/-Ordner (config-model.js fehlt): ${ref}`);
  }
  return ref;
}
export const REF = requireRef();
export const DATA_DIR = path.join(REPO, 'crates/dvhub-config/data');
export const TESTDATA = path.join(REPO, 'testdata/config');
export const PROFILE_DIR = path.join(REPO, 'testdata/hersteller');

// Feste Uhr für deterministische Golden-Dateien (Akku-Ausbaustufen, Backup-Name).
// Muss vor dem Laden der Referenz-Module gesetzt werden; Date.UTC/parse bleiben echt.
export const DEFAULT_NOW_ISO = '2026-11-10T12:00:00.000Z';
export function installFixedClock(iso = process.env.DVHUB_ORACLE_NOW || DEFAULT_NOW_ISO) {
  const RealDate = globalThis.Date;
  const NOW = RealDate.parse(iso);
  if (!Number.isFinite(NOW)) throw new Error(`DVHUB_ORACLE_NOW ungültig: ${iso}`);
  class FixedDate extends RealDate {
    constructor(...args) {
      if (args.length === 0) super(NOW);
      else super(...args);
    }
    static now() {
      return NOW;
    }
  }
  globalThis.Date = FixedDate;
  return NOW;
}

export function refCommit() {
  try {
    return execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
  } catch {
    return 'unbekannt';
  }
}

// Zweig der Referenz. Wegwerf-Worktrees stehen „detached“ (rev-parse liefert dann HEAD); dann der lokale Zweig,
// der den Commit enthält (name-rev), damit SOURCE.txt die Ref nennt und nicht den Ordner.
export function refBranch() {
  try {
    const head = execFileSync('git', ['-C', REF, 'rev-parse', '--abbrev-ref', 'HEAD'], { encoding: 'utf8' }).trim();
    if (head !== 'HEAD') return head;
    const named = execFileSync('git', ['-C', REF, 'name-rev', '--name-only', '--no-undefined', '--refs=refs/heads/*', 'HEAD'],
      { encoding: 'utf8' }).trim();
    return `${named.replace(/[~^].*$/, '')}, detached`;
  } catch {
    return 'unbekannt';
  }
}

export function refDirty() {
  try {
    const out = execFileSync('git', ['-C', REF, 'status', '--porcelain', '--', 'config-model.js', 'config-redaction.js',
      'battery-stages.js', 'util.js', 'tz-fast.js', 'services'], { encoding: 'utf8' });
    return out.trim().length > 0;
  } catch {
    return null;
  }
}

export async function importRef(rel) {
  return import(path.join(REF, rel));
}

export function writeJson(file, value) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(value, null, 2) + '\n');
}

export function mkTemp(prefix) {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}
