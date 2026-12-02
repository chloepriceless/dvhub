// M37 (Feld 02.12.2026): Plausibilität des Ladestands je Sungrow-WR.
//
// Am 02.12. meldete ein WR rund um einen Verbindungsabbruch einmal 0 % statt keines Werts. Das kapazitäts-
// gewichtete Mittel fiel dadurch von 95,8 auf 48,1 %, und der Netzstrom-Zähler kappte am falschen Inhalt: 3,9 kWh
// Netzstrom wurden für immer als Verlust gebucht. Ein echter Akku ändert seinen Ladestand nicht in Sekunden um
// Dutzende Prozentpunkte (10 kW an 9,6 kWh sind rund 1,7 Punkte je Minute).
//
// Regel: Ein neuer Wert gilt, wenn er höchstens TOLERANZ + RATE × Minuten seit dem letzten geprüften Wert von diesem
// abweicht. Sonst ist er unsicher: Der letzte geprüfte Wert wird gehalten (nie eine 0 einrechnen), und der Wert ist
// als unsicher markiert, damit der Netzstrom-Zähler nicht kappt. Bleibt der neue Wert lange genug stabil (mehrere
// Lesungen über CONFIRM_MS), gilt er als echt (z. B. Kalibrierung des Akkus) — auch dieser eine Schritt ist noch
// unsicher. Ohne geprüften Wert seit HOLD_MAX_MS gibt es nichts zu halten: dann null (unbekannt) statt des Rohwerts.
//
// Rein bis auf den Zustand je Schlüssel; die Zeit kommt monoton vom Aufrufer.

export const SOC_GUARD_TOLERANCE_PCT = 3;          // Stufen (Slave meldet ganze Prozent) und Rauschen
export const SOC_GUARD_RATE_PCT_PER_MIN = 4;       // gut das Doppelte des schnellsten echten Verlaufs
export const SOC_GUARD_CONFIRM_COUNT = 5;          // so viele zueinander passende Lesungen …
export const SOC_GUARD_CONFIRM_MS = 5 * 60_000;    // … über mindestens diese Zeit, bevor ein Sprung gilt
export const SOC_GUARD_HOLD_MAX_MS = 10 * 60_000;  // so lange wird der letzte geprüfte Wert höchstens gehalten
export const SOC_GUARD_MAX_ALLOWED_PCT = 40;       // auch nach langer Pause (WR weg) nie mehr Sprung ohne Bestätigung

const fin = (v) => v != null && v !== '' && Number.isFinite(Number(v));

/**
 * @returns {{ check(key:string, raw:number|null, opts?:{monoMs:number}):
 *   {socPct:number|null, uncertain:boolean, reason:string|null, raw:number|null},
 *   reset(key?:string):void, snapshot():object }}
 */
export function createSungrowSocGuard({
  tolerancePct = SOC_GUARD_TOLERANCE_PCT,
  ratePctPerMin = SOC_GUARD_RATE_PCT_PER_MIN,
  confirmCount = SOC_GUARD_CONFIRM_COUNT,
  confirmMs = SOC_GUARD_CONFIRM_MS,
  holdMaxMs = SOC_GUARD_HOLD_MAX_MS,
  maxAllowedPct = SOC_GUARD_MAX_ALLOWED_PCT,
} = {}) {
  const st = new Map();

  function check(key, raw, { monoMs } = {}) {
    const t = Number(monoMs);
    if (!fin(raw) || !Number.isFinite(t)) {
      // Kein Wert: nichts lernen, nichts halten — „unbekannt“ behandeln die Verbraucher selbst.
      return { socPct: null, uncertain: false, reason: null, raw: fin(raw) ? Number(raw) : null };
    }
    const v = Number(raw);
    const s = st.get(key);
    if (!s) {
      st.set(key, { trusted: v, trustedMono: t, pending: null });
      return { socPct: v, uncertain: false, reason: null, raw: v };
    }
    const minutes = Math.max(0, t - s.trustedMono) / 60_000;
    // Nach einer langen Pause (WR nicht erreichbar) wächst die Spanne nicht unbegrenzt: eine 0 direkt nach dem
    // Wiederverbinden muss sich auch dann erst bestätigen.
    const allowed = Math.min(maxAllowedPct, tolerancePct + ratePctPerMin * minutes);
    if (Math.abs(v - s.trusted) <= allowed) {
      s.trusted = v; s.trustedMono = t; s.pending = null;
      return { socPct: v, uncertain: false, reason: null, raw: v };
    }
    // Unplausibler Sprung: Kandidat sammeln.
    if (s.pending && Math.abs(v - s.pending.value) <= tolerancePct) {
      s.pending.count += 1;
      s.pending.value = v;
    } else {
      s.pending = { value: v, sinceMono: t, count: 1 };
    }
    if (s.pending.count >= confirmCount && t - s.pending.sinceMono >= confirmMs) {
      s.trusted = v; s.trustedMono = t; s.pending = null;
      return { socPct: v, uncertain: true, reason: 'soc_rebased', raw: v };
    }
    if (t - s.trustedMono <= holdMaxMs) {
      return { socPct: s.trusted, uncertain: true, reason: 'soc_implausible', raw: v };
    }
    return { socPct: null, uncertain: true, reason: 'soc_implausible', raw: v };
  }

  function reset(key) {
    if (key == null) st.clear(); else st.delete(key);
  }

  function snapshot() {
    const out = {};
    for (const [k, s] of st) out[k] = { trusted: s.trusted, pending: s.pending ? { value: s.pending.value, count: s.pending.count } : null };
    return out;
  }

  return { check, reset, snapshot };
}
