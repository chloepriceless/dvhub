import { randomUUID } from 'node:crypto';

import { isMinuteRow, minuteStart, quarterStart } from './services/live-minutes.js';
import { pickMonoNow } from './services/mono-clock.js';

function toIso(value) {
  return new Date(value).toISOString();
}

// Der Schreibpuffer stempelt den Probenabstand in ganzen Sekunden mit
// Rundungsübertrag (createTelemetryWriteBuffer): ein exakter Abstand ≤ X s
// ergibt einen Stempel ≤ X + 1 s (5,3-s-Zyklus → 5 und 6). Feine Ansichten
// (Fenster unter einer Viertelstunde) lassen darum 1 s mehr zu, sonst fielen
// Proben nur wegen des Übertrags heraus (Codex aabaca15). Grobe Grenzen
// (≥ 900 s, VRM-/Rollup-Zeilen) bleiben genau.
export const RESOLUTION_CARRY_SLACK_SECONDS = 1;
export function resolutionFilterLimit(maxSeconds) {
  const n = Number(maxSeconds);
  if (!Number.isFinite(n)) return maxSeconds;
  return n < 900 ? n + RESOLUTION_CARRY_SLACK_SECONDS : n;
}

export function normalizePollIntervalMs(value, minimumMs = 1000) {
  const numeric = Number(value);
  if (!Number.isFinite(numeric) || numeric <= 0) return minimumMs;
  return Math.max(minimumMs, Math.round(numeric));
}

export function createSerialTaskRunner({ task, queueWhileRunning = true }) {
  let inFlight = null;
  let queued = false;

  async function runLoop() {
    do {
      queued = false;
      await task();
    } while (queued);
  }

  return {
    async run() {
      if (inFlight) {
        queued = queueWhileRunning ? true : queued;
        return inFlight;
      }
      inFlight = runLoop().finally(() => {
        inFlight = null;
      });
      return inFlight;
    },
    isRunning() {
      return Boolean(inFlight);
    }
  };
}

/**
 * Lohnt ein neuer Versuch? Ja bei allem, was vorbeigeht (Datenbank weg, Neustart, Platte voll). Nein bei ungültigen
 * Daten (SQLSTATE 22…/23…): Die scheitern jedes Mal gleich und blockierten sonst alle Pakete dahinter.
 */
export function isRetryableWriteError(error) {
  return !/^2[23]/.test(String(error?.code ?? ''));
}

// batchMs (2026-10-01, SD-Karte): die 5-s-Zeilen werden im RAM gesammelt und
// nur alle batchMs als EIN Block geschrieben — volle Auflösung, aber ein
// Schreibvorgang pro Minute statt zwölf. force (Beenden) schreibt sofort.
// maxQueuedRows begrenzt den RAM, falls die Datenbank länger weg ist (älteste
// Zeilen fallen dann weg).
export function createTelemetryWriteBuffer({
  flushIntervalMs = 5000,
  batchMs = 0,
  maxQueuedRows = 20000,
  retryMs = 30_000,
  // Eigene 5-s-Live-Werte als Minutenwerte und 15-min-Pakete (services/live-minutes.js): Die laufende Minute bleibt im
  // RAM, die 5-s-Werte einer Viertelstunde gehen erst nach ihrem Ende als Paket mit. Nur mit Sammeln (batchMs > 0).
  liveMinutes = false,
  now: nowArg = null,
  monoNow: monoNowArg = null,
  buildSamples,
  writeSamples
}) {
  const now = nowArg || (() => Date.now());
  // A26: Abstände (Schreibtakt, Probenabstand resolution_seconds) monoton — ein Sprung der Systemzeit vorwärts gäbe
  // einer Probe sonst Stunden Gültigkeit (Energie in der Historie), rückwärts nur 1 s. ts bleibt Systemzeit.
  const mono = pickMonoNow(monoNowArg, nowArg);
  let pendingSnapshot = null;
  let lastFlushedAt = null;
  let queue = [];
  let lastWriteAt = null;
  let lastQuarter = null;
  let roundingCarryS = 0;

  function writeQueued(force) {
    // Ohne neue Werte nur noch ein fälliges Paket schreiben (Abfrage steht still), beim Beenden auch das angefangene.
    if (!queue.length && !(packQueue.length && (force || packDue()))) return;
    const t = Number(mono());
    // Neue Viertelstunde (Systemzeit): die vorige sofort vollständig speichern. Sonst läse jemand kurz danach eine
    // halbe Viertelstunde (Prognose, Peak Shaving, Historie).
    const quarter = Math.floor(Number(now()) / 900_000);
    const quarterDone = lastQuarter !== null && quarter !== lastQuarter;
    lastQuarter = quarter;
    if (!force && !quarterDone && batchMs > 0 && lastWriteAt != null && (t - lastWriteAt) < batchMs) return;
    if (lastWriteAt == null && !force && batchMs > 0) { lastWriteAt = t; return; }
    writeNow(t, force);
  }

  // 5-s-Live-Werte, deren Viertelstunde noch nicht als Paket gespeichert ist (nur mit liveMinutes).
  let packQueue = [];
  const live = liveMinutes && batchMs > 0;
  const packDue = () => packQueue.some((row) => new Date(row.ts).getTime() < quarterStart(Number(now())));

  function writeNow(t = Number(mono()), force = false) {
    let rows = queue;
    let pack = null;
    if (live) {
      // Ohne force: die laufende Minute und die laufende Viertelstunde bleiben im RAM.
      const wallNow = Number(now());
      const minuteCut = force ? Infinity : minuteStart(wallNow);
      const quarterCut = force ? Infinity : quarterStart(wallNow);
      // Zeitstempel weit nach „jetzt“ (Uhr gesprungen): sofort schreiben, sonst blieben sie unbegrenzt im RAM.
      const future = wallNow + 120_000;
      const msOf = (row) => new Date(row.ts).getTime();
      const waits = (row, cut) => { const ms = msOf(row); return ms >= cut && ms < future; };
      const keep = [];
      rows = [];
      for (const row of queue) (isMinuteRow(row) && waits(row, minuteCut) ? keep : rows).push(row);
      for (const row of rows) if (isMinuteRow(row)) packQueue.push(row);
      const due = packQueue.filter((row) => !waits(row, quarterCut));
      if (due.length) {
        pack = due;
        packQueue = packQueue.filter((row) => waits(row, quarterCut));
      }
      queue = keep;
    } else {
      queue = [];
    }
    lastWriteAt = t;
    if (rows.length || pack) run(rows, pack);
  }

  // Puffer voll: sofort schreiben statt verwerfen. Nur wenn schon zwei Pakete hängen (Datenbank antwortet nicht),
  // fallen die ältesten Werte weg, sonst liefe der Speicher voll.
  function push(rows) {
    queue.push(...rows);
    if (queue.length < maxQueuedRows) return;
    if (pendingWrites.size < 2) writeNow();
    else if (queue.length > maxQueuedRows) queue = queue.slice(queue.length - maxQueuedRows);
  }

  // Laufende Schreibvorgänge merken: drain() wartet beim Beenden darauf.
  const pendingWrites = new Set();
  function track(promise) {
    const p = promise.finally(() => pendingWrites.delete(p));
    pendingWrites.add(p);
  }

  /** @returns {Promise<boolean>} false = nicht gespeichert (Fehler oder writeSamples liefert false) */
  async function attempt(job) {
    try {
      // Dasselbe opts-Objekt bei jeder Wiederholung: Der Store merkt sich darin den Weg (opts.path).
      if (live && !job.opts) job.opts = { batchId: job.id, pack: job.pack };
      const result = live ? writeSamples(job.rows, job.opts) : writeSamples(job.rows);
      return (await result) !== false;
    } catch { return false; }
  }

  // Nicht gespeicherte Pakete bleiben unverändert im RAM und kommen später noch einmal (mit 5-min-Paketen fehlten
  // sonst nach einer kurzen Störung bis zu 5 Minuten, auch in der Energie). Doppelt gezählt wird dabei nichts, auch
  // wenn nur die Antwort auf das COMMIT verloren ging: writeSamples zählt Energie nur für neu eingefügte Zeilen.
  // Begrenzt auf maxQueuedRows, dann fallen die ältesten Pakete weg. Die Reihenfolge richtet sich nach dem ersten
  // Versuch (nr), nicht danach, welcher zuerst scheitert: Schreibvorgänge können sich überlappen.
  let failed = [];
  let lastNr = 0;
  // Kennung je Paket, über Neustarts eindeutig: Wiederholungen nutzen dieselbe (kein doppeltes Zählen).
  const bootId = randomUUID();
  let lastRetryAt = null;
  let retrying = false;
  // Pakete zählen nicht: Sie sind dieselben 5-s-Werte wie die Minutenwerte daneben, die Grenze gilt für die Zeit.
  const failedRows = () => failed.reduce((n, job) => n + job.rows.length, 0);

  function keepFailed(job) {
    if (!failed.length) lastRetryAt = Number(mono());
    failed.push(job);
    failed.sort((a, b) => a.nr - b.nr);
    while (failed.length > 1 && failedRows() > maxQueuedRows) failed.shift();
  }

  // Minutenwerte (liveMinutes): streng der Reihe nach speichern. Eine Minute kann in zwei Paketen stehen (Beenden,
  // voller Puffer); erster und letzter Wert stimmen nur, wenn das ältere zuerst ankommt. Solange ein älteres Paket
  // nicht gespeichert ist, wartet jedes neuere dahinter (retryAll schreibt sie in Reihenfolge).
  let chain = Promise.resolve();

  function run(rows, pack = null) {
    lastNr += 1;
    const job = { nr: lastNr, id: `${bootId}-${lastNr}`, rows, pack };
    if (live) {
      const step = chain.then(async () => {
        if (failed.length) { keepFailed(job); return; }
        if (!(await attempt(job))) keepFailed(job);
      });
      chain = step;
      track(step);
      return;
    }
    track(attempt(job).then((ok) => {
      if (!ok) keepFailed(job);
    }));
  }

  async function retryAll() {
    retrying = true;
    try {
      while (failed.length) {
        const job = failed[0];
        lastRetryAt = Number(mono());
        if (!(await attempt(job))) return;
        failed = failed.filter((other) => other !== job);
      }
    } finally {
      retrying = false;
    }
  }

  function retryFailed(force = false) {
    if (!failed.length || retrying) return;
    if (!force && Number(mono()) - lastRetryAt < retryMs) return;
    track(retryAll());
  }

  /**
   * Einzelne Messwerte anderer Quellen (MQTT-Kacheln, TeslaMate) mit in das nächste Paket legen, statt jeden für sich
   * zu speichern: Jeder eigene Commit schreibt Protokoll und Dateisystem auf die Platte. Ohne Sammeln sofort.
   */
  function enqueue(rows) {
    if (!Array.isArray(rows) || !rows.length) return;
    if (!(batchMs > 0)) { run(rows); return; }
    push(rows);
  }

  function capture(snapshot) {
    pendingSnapshot = {
      ...snapshot,
      capturedAt: Number(now()),
      ts: toIso(snapshot.ts || now())
    };
  }

  function flush({ force = false } = {}) {
    retryFailed();
    // Auch ohne neue Live-Werte (Gerät aus) schreiben, was andere Quellen eingereiht haben.
    if (!pendingSnapshot) { writeQueued(force); return false; }
    const currentNow = Number(mono());
    if (!force && lastFlushedAt != null && (currentNow - lastFlushedAt) < flushIntervalMs) {
      return false;
    }

    // Abstand zur vorigen gespeicherten Probe in ganzen Sekunden (Spalte
    // resolution_seconds ist INTEGER). Der Rundungsrest wird in die nächste
    // Probe mitgenommen (Fable R3, P2-1): einzeln gerundet zählten 5,3-s-Zyklen
    // als 5 s, ein Slot kam nur auf ~845 s Abdeckung (nie „vollständig“) und
    // ~6 % zu wenig Energie, 5,6-s-Zyklen als 6 s (Überzählung verdeckte
    // Lücken). Mit Übertrag folgt die Summe der echten Zeit auf ±0,5 s.
    let resolutionSeconds;
    if (lastFlushedAt == null) {
      resolutionSeconds = Math.max(1, Math.round(Number(pendingSnapshot.resolutionSeconds || 1)) || 1);
      roundingCarryS = 0;
    } else {
      const exactS = (currentNow - lastFlushedAt) / 1000 + roundingCarryS;
      resolutionSeconds = Math.max(1, Math.round(exactS));
      // Begrenzt: sehr kurze Zwangs-Schreibvorgänge (force, < 0,5 s) stempeln
      // 1 s und dürfen keinen wachsenden Rückstand aufbauen.
      roundingCarryS = Math.min(0.5, Math.max(-0.5, exactS - resolutionSeconds));
    }

    const rows = buildSamples({
      ...pendingSnapshot,
      resolutionSeconds
    });
    if (Array.isArray(rows) && rows.length) {
      if (batchMs > 0) {
        push(rows);
      } else {
        run(rows);
      }
    }
    pendingSnapshot = null;
    lastFlushedAt = currentNow;
    if (batchMs > 0) writeQueued(force);
    return true;
  }

  return {
    capture,
    flush,
    enqueue,
    /** Alles schreiben und warten, bis es gespeichert ist (Beenden). */
    async drain() {
      flush({ force: true });
      while (pendingWrites.size) await Promise.all([...pendingWrites]);
      // Noch ein Versuch für alles, was nicht gespeichert ist. Danach endet drain(), auch wenn die Datenbank weg ist.
      retryFailed(true);
      while (pendingWrites.size) await Promise.all([...pendingWrites]);
    },
    hasPending() {
      return Boolean(pendingSnapshot) || queue.length > 0 || packQueue.length > 0 || failed.length > 0;
    },
    queuedRows: () => queue.length,
    /** Zeilen, die nach einem Fehler auf den nächsten Versuch warten. */
    failedRows
  };
}

/**
 * Steuerbefehle fürs Protokoll (event_type control_write, alle paar Sekunden einer) sammeln und gebündelt speichern.
 * Alle anderen Ereignisse gehen sofort durch: Sie sind selten, und sie zählen bei einer Störung am meisten.
 * @param {{ batchMs: number, writeEvents: (events: object[]) => any, maxQueued?: number, now?: () => number, monoNow?: () => number }} o
 */
export function createControlEventBuffer({ batchMs, writeEvents, maxQueued = 5000, now: nowArg = null, monoNow: monoNowArg = null }) {
  const now = nowArg || (() => Date.now());
  const mono = pickMonoNow(monoNowArg, nowArg);
  let queue = [];
  let firstAt = null;
  const pending = new Set();

  function flush({ force = false } = {}) {
    if (!queue.length) return;
    if (!force && Number(mono()) - firstAt < batchMs) return;
    const events = queue;
    queue = [];
    firstAt = null;
    const p = Promise.resolve(writeEvents(events)).catch(() => {}).finally(() => pending.delete(p));
    pending.add(p);
  }

  return {
    /** @returns {boolean} true = eingereiht, false = der Aufrufer speichert selbst (sofort) */
    add(event) {
      if (!(batchMs > 0) || event?.eventType !== 'control_write') return false;
      if (firstAt === null) firstAt = Number(mono());
      // Zeitpunkt jetzt festhalten: Ohne ts gälte sonst die Zeit des späteren Schreibens.
      queue.push({ ...event, ts: toIso(event.ts ?? now()) });
      if (queue.length >= maxQueued) flush({ force: true });
      return true;
    },
    flush,
    async drain() {
      flush({ force: true });
      while (pending.size) await Promise.all([...pending]);
    },
    queued: () => queue.length
  };
}
