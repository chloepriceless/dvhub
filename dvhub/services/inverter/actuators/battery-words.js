// services/inverter/actuators/battery-words.js — 32-bit-Registerwerte der Akku-Treiber (Huawei, SolarEdge): Wort-
// reihenfolge am Gerät ermitteln, U32/I32 lesen und schreiben. Reine Helfer ohne Zustand (vormals battery-loop.js).

/**
 * 32-bit-Wortreihenfolge am Gerät aus einem bekannten Wert ermitteln, wenn das offizielle Dokument sie nicht nennt:
 * genau eine der beiden Lesarten muss plausibel sein, sonst null (dann schreibt DVhub nichts).
 * @param {number[]} regs zwei Register
 * @param {(regs: number[], order: 'be'|'le') => number|null} decode
 * @param {(v: number) => boolean} plausible
 */
export function detectWordOrder(regs, decode, plausible) {
  if (!Array.isArray(regs) || regs.length < 2) return null;
  const ok = (order) => { const v = decode(regs, order); return v != null && Number.isFinite(v) && plausible(v); };
  const be = ok('be');
  const le = ok('le');
  if (be === le) return null;
  return be ? 'be' : 'le';
}

/** U32/I32 aus zwei Registern in der gegebenen Wortreihenfolge. */
export function decode32(regs, order = 'be', signed = false) {
  if (!Array.isArray(regs) || regs.length < 2) return null;
  const hi = order === 'le' ? regs[1] : regs[0];
  const lo = order === 'le' ? regs[0] : regs[1];
  let v = ((Number(hi) & 0xffff) * 0x10000) + (Number(lo) & 0xffff);
  if (signed && v > 0x7fffffff) v -= 0x100000000;
  return v;
}

/** U32/I32 in zwei Register in der gegebenen Wortreihenfolge. */
export function encode32(value, order = 'be') {
  const n = Math.round(Number(value));
  if (!Number.isFinite(n)) throw new Error('invalid 32-bit write value');
  const u = n < 0 ? n + 0x100000000 : n;
  if (u < 0 || u > 0xffffffff) throw new Error(`32-bit write value out of range: ${value}`);
  const words = [Math.floor(u / 0x10000) & 0xffff, u & 0xffff];
  return order === 'le' ? words.reverse() : words;
}
