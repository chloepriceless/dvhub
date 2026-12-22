// services/wallbox/steps.js — Bausteine für Befehle aus mehreren Schritten.
//
// Die EOS-Brücke gibt jedem Befehl Optionen mit:
//   limited   Eine Leistungsgrenze gilt: erst den Strom setzen (einzeln
//             quittiert), dann freigeben; nie mehr Strom als verlangt.
//   resend    Der gemerkte Strom gilt nicht als gesendet (unklarer Befehl oder
//             belegte Überschreitung). Der Startbefehl bleibt gemerkt — eine von
//             Hand gestoppte Box darf dadurch nicht anlaufen.
//   proceed   () => boolean, vor jedem weiteren Schritt: Not-Halt oder eine
//             strengere Grenze beendet die Folge.
// Ohne Optionen bleiben die Befehle, wie sie sind.

export const STEP_ABORTED = Object.freeze({ ok: false, aborted: true, error: 'abgebrochen (Not-Halt oder strengere Grenze)' });
/** Die Box kann so wenig Strom nicht: nichts gesendet, die Brücke stoppt. */
export const BELOW_MIN = Object.freeze({ ok: false, error: 'below_min' });

export function mayProceed(opts) {
  return typeof opts?.proceed !== 'function' || opts.proceed() === true;
}

/** Wie mayProceed, als Ausnahme (für Treiber, die Fehler als Ausnahme melden). */
export function checkStep(opts) {
  if (!mayProceed(opts)) throw new Error(STEP_ABORTED.error);
}

const REWRITE_MS = 5 * 60_000;
const RESEND_MIN_MS = 5_000;

/**
 * Schreib-Merker: denselben Wert höchstens alle 5 min schreiben (schont die
 * Box), mit resend frühestens nach 5 s. Der Merker gilt erst nach der Quittung
 * — vor jedem Schreiben wird er gelöscht, damit nach einem Fehler oder einer
 * verlorenen Antwort kein alter Wert als „gesendet“ zählt.
 */
export function createWriteMemo(now) {
  const written = new Map();
  return {
    value: (key) => written.get(key)?.value,
    /** @returns {Promise<boolean>} true = wirklich geschrieben */
    async write(key, value, send, { force = false, resend = false } = {}) {
      const last = written.get(key);
      if (!force && last && last.value === value && now() - last.at < (resend ? RESEND_MIN_MS : REWRITE_MS)) return false;
      written.delete(key);
      await send();
      written.set(key, { value, at: now() });
      return true;
    },
  };
}
