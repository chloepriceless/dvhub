// Laufzeit der Zustandsleser-Hülle beim Abspielen (verify.mjs registriert loader.mjs mit dieser Datei als Laufzeit,
// nur für Module mit `ambient: true`). Innerhalb eines abgespielten Aufrufs liefert jeder Aufruf eines Zustandslesers
// die aufgezeichnete Antwort — nach Reihenfolge und Argumenten geprüft (Codex 5d05d75 P2: sonst ginge ein Vektor mit
// widersprüchlicher Eingabe durch). Außerhalb eines Aufrufs: das Original.

import { canonical, decode, encode } from './serialize.mjs';
import { describe, nextEntry, replayAls } from './replay-context.mjs';

export function __vecRegister() {}

export function __vecCall(modul, name, orig, self, args, newTarget) {
  if (typeof orig !== 'function') return orig;
  if (newTarget) return Reflect.construct(orig, args, newTarget);
  const cur = replayAls.getStore();
  if (!cur) return Reflect.apply(orig, self, args);
  const target = `${modul}#${name}`;
  const e = nextEntry(cur);
  if (!e || e.call !== target) throw cur.fail(`${cur.name}: Zustandsleser ${target} statt ${describe(e)}`);
  cur.pos += 1;
  if (canonical(encode(args)) !== canonical(e.args)) throw cur.fail(`${cur.name}: Zustandsleser ${target} mit anderen Argumenten`);
  if ('throws' in e) throw decode(e.throws);
  return decode(e.result);
}
