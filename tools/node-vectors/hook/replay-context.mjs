// Gemeinsamer Abspiel-Kontext für verify.mjs und replay-ambient.mjs (eine Instanz je Prozess).
// Je laufendem Aufruf/Ereignis ein Kontext { ext, pos, name, withRefs, fail, enc, dec }: die aufgezeichneten Eingänge
// (Rückrufe, Uhr, Zustandsleser) werden in genau dieser Reihenfolge verbraucht.

import { AsyncLocalStorage } from 'node:async_hooks';

export const replayAls = new AsyncLocalStorage();

/** Nächster aufgezeichneter Eingang (oder undefined). */
export function nextEntry(cur) {
  return cur.ext[cur.pos];
}

export function describe(e) {
  if (!e) return 'nichts';
  if ('cb' in e) return `Rückruf ${e.cb}`;
  if ('clock' in e) return `Uhr ${e.clock}`;
  if ('call' in e) return `Zustandsleser ${e.call}`;
  return JSON.stringify(e).slice(0, 80);
}
