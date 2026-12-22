// services/raw-retention.js — wann 5-s-Rohwerte weg dürfen, und wie.
//
// SCHNITTSTELLE (Speicher-Konzept 23.11.2026, S3/S4; Zusammenführen mit
// feat/speicher-stufen-1min): „Rohwerte älter als X dürfen weg, wenn die
// verdichteten Werte (1 min / 15 min) dafür vorhanden sind.“
//
//   rawCompactedUntil(query) → Date | null
//     Bis wohin sind die Rohwerte verdichtet? Rohwerte JÜNGER als dieser
//     Zeitpunkt werden nie entfernt. null = nichts verdichtet → nichts löschen.
//     Seit 24.11.2026: aggregatedUntil() der Datenstufen (telemetry-tiers.js) —
//     bis dahin stehen 1-min- UND 15-min-Werte für ALLE Reihen vollständig.
//     Vorher war es der letzte Slot in energy_slots_15m (nur Energie-Reihen).
//
//   rawPruneCutoff({ keepDays, now, compactedUntil }) → Date | null
//     min(jetzt − keepDays, compactedUntil); null, wenn nichts weg darf.
//
//   pruneRawBefore(db, { before, timescale }) → { mode, before }
//     Entfernt 5-s-LIVE-Rohwerte vor `before`. Preise (series_key price%) und
//     Nicht-Live-Reihen (Importe, Altdaten) bleiben immer. Mit TimescaleDB
//     blockweise per drop_chunks (geht auch unter Apache; Preise/Altdaten
//     werden je Portion gesichert und in 30-Tage-Blöcke zurückgeschrieben, außer
//     bei fast voller Platte in derselben Transaktion), ohne TimescaleDB in
//     Portionen per DELETE.
//
// Aufrufer: storage-guard.js (Profil-Aufbewahrung je Lauf und Notfall-Stufen
// bei „kritisch“).

import { aggregatedUntil, TIER_SOURCE_MAX_RES_S } from './telemetry-tiers.js';

// Was keine Aufbewahrung löscht: Preise, Nicht-Live-Reihen (Importe, Altdaten) und grobe Live-Proben (≥ 15 min,
// z. B. nach einer langen Abfragepause) — die Stufen verdichten sie nicht, ohne sie wären sie ersatzlos weg
// (Codex Integration 24.11.). Sie sind selten und klein.
const KEEP_ROWS_SQL = `(scope <> 'live' OR series_key LIKE 'price%' OR resolution_seconds >= ${TIER_SOURCE_MAX_RES_S})`;
const FINE_LIVE_SQL = `scope = 'live' AND series_key NOT LIKE 'price%' AND resolution_seconds < ${TIER_SOURCE_MAX_RES_S}`;

export async function rawCompactedUntil(query) {
  const v = await aggregatedUntil({ query });
  return v ? new Date(v) : null;
}

export function rawPruneCutoff({ keepDays, now = Date.now(), compactedUntil }) {
  if (!(Number(keepDays) > 0) || !compactedUntil) return null;
  const t = Math.min(now - Number(keepDays) * 86_400_000, new Date(compactedUntil).getTime());
  return Number.isFinite(t) ? new Date(t) : null;
}

/** Alter des ältesten 5-s-Live-Rohwerts in Tagen (oder null). */
export async function oldestLiveRawDays(query) {
  try {
    const r = await query(`SELECT extract(epoch FROM now() - (SELECT min(ts_utc) FROM timeseries_samples WHERE ${FINE_LIVE_SQL})) / 86400 AS d`);
    const d = Number(r.rows?.[0]?.d);
    return Number.isFinite(d) ? d : null;
  } catch (e) {
    if (e?.code !== OUT_OF_LOCKS) throw e;
    const t = await oldestLiveRawByChunks(query);
    if (t == null) return null;
    const r = await query('SELECT extract(epoch FROM now() - $1::timestamptz) / 86400 AS d', [new Date(t).toISOString()]);
    const d = Number(r.rows?.[0]?.d);
    return Number.isFinite(d) ? d : null;
  }
}

/** Ältester 5-s-Live-Rohwert (ohne Preise) als ms, oder null. */
export async function oldestLiveRawMs(query) {
  try {
    const r = await query(`SELECT min(ts_utc) AS t FROM timeseries_samples WHERE ${FINE_LIVE_SQL}`);
    const v = r.rows?.[0]?.t;
    return v ? new Date(v).getTime() : null;
  } catch (e) {
    if (e?.code !== OUT_OF_LOCKS) throw e;
    return oldestLiveRawByChunks(query);
  }
}

// „out of shared memory“: die Abfrage berührt mehr Blöcke, als PostgreSQL
// gleichzeitig sperren kann (z. B. nach einem Import über Jahre). Ohne diesen
// Ersatzweg käme das Löschen, das die Blöcke zusammenlegt, nie zum Zug.
const OUT_OF_LOCKS = '53200';

/** Wie oben, aber portionsweise vom ältesten Block an. */
async function oldestLiveRawByChunks(query) {
  const list = (await query(`SELECT range_start, range_end FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' ORDER BY range_start`)).rows || [];
  for (let i = 0; i < list.length; i += PRUNE_CHUNKS_PER_TX) {
    const part = list.slice(i, i + PRUNE_CHUNKS_PER_TX);
    const r = await query(`SELECT min(ts_utc) AS t FROM timeseries_samples WHERE ${FINE_LIVE_SQL}
      AND ts_utc >= $1 AND ts_utc < $2`, [new Date(part[0].range_start).toISOString(), new Date(part.at(-1).range_end).toISOString()]);
    if (r.rows?.[0]?.t) return new Date(r.rows[0].t).getTime();
  }
  return null;
}

/** Zahl der Blöcke vor `before`, die noch nicht in 30-Tage-Blöcken liegen. */
export async function smallChunksBefore(query, before) {
  const r = await query(`SELECT count(*) AS n FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND range_end <= $1
      AND range_end - range_start < INTERVAL '${KEEP_CHUNK_INTERVAL}'`, [new Date(before).toISOString()]);
  return Number(r.rows?.[0]?.n) || 0;
}

/**
 * Nächste Einheit für den Notfall-Pfad: mit TimescaleDB der älteste Block (nur
 * ganze Blöcke lassen sich ohne Umbau löschen — auch alte 7-Tage-Blöcke), sonst
 * der älteste UTC-Tag. { fromMs, toMs } oder null.
 */
export async function oldestRawUnit(query, { timescale }) {
  const oldest = await oldestLiveRawMs(query);
  if (oldest == null) return null;
  if (timescale) {
    try {
      const r = await query(`SELECT range_start, range_end FROM timescaledb_information.chunks
        WHERE hypertable_name = 'timeseries_samples' AND range_end > $1 ORDER BY range_start LIMIT 1`, [new Date(oldest).toISOString()]);
      const c = r.rows?.[0];
      if (c?.range_start && c?.range_end) return { fromMs: new Date(c.range_start).getTime(), toMs: new Date(c.range_end).getTime() };
    } catch { /* dann tageweise */ }
  }
  const day = Math.floor(oldest / 86_400_000) * 86_400_000;
  return { fromMs: day, toMs: day + 86_400_000 };
}

/**
 * Stehen für JEDE Viertelstunde in [fromMs, toMs), in der es 5-s-Live-Rohwerte
 * gibt, 15-min-Werte da — und zwar JE REIHE (series_key, scope, source)? Ersatz
 * ist die Stufe timeseries_samples_15m derselben Reihe oder, für die
 * Energie-Reihen, ein Slot in energy_slots_15m mit demselben series_key. Eine
 * einzelne Zeile reicht nicht (Codex ee43127e), eine Zeile einer ANDEREN Reihe
 * auch nicht (Codex Integration 24.11., P1): auf einer aufgerüsteten Box steht
 * energy_slots_15m schon für jede Viertelstunde, die Stufen sind aber noch nicht
 * nachgefüllt — Spannungen, Phasen usw. wären sonst ohne Ersatz weg.
 * Ungültige Proben („invalid“) und Proben ohne Wert zählen nicht — sie
 * verdichten die Stufen nie und sperrten das Löschen sonst für immer. Grobe
 * Live-Proben (≥ 15 min) zählen nicht: pruneRawBefore behält sie (KEEP_ROWS_SQL).
 * Fehlt die Stufen-Tabelle, zählt nur energy_slots_15m.
 */
export async function has15mFor(query, fromMs, toMs) {
  const p = [new Date(fromMs).toISOString(), new Date(toMs).toISOString()];
  const raw = `SELECT DISTINCT date_bin('15 minutes', ts_utc, TIMESTAMPTZ '2000-01-01') AS q, series_key, scope, source
      FROM timeseries_samples
      WHERE ${FINE_LIVE_SQL} AND ts_utc >= $1 AND ts_utc < $2
        AND quality <> 'invalid' AND (value_num IS NOT NULL OR value_text IS NOT NULL)`;
  const energy = `EXISTS (SELECT 1 FROM energy_slots_15m e WHERE e.slot_start_utc = r.q AND e.series_key = r.series_key)`;
  const withTier = `SELECT count(*) AS missing FROM (${raw}) r
      WHERE NOT ${energy}
        AND NOT EXISTS (SELECT 1 FROM timeseries_samples_15m t
          WHERE t.series_key = r.series_key AND t.scope = r.scope AND t.source = r.source AND t.bucket_ts = r.q)`;
  const energyOnly = `SELECT count(*) AS missing FROM (${raw}) r WHERE NOT ${energy}`;
  let r;
  try { r = await query(withTier, p); } catch (e) {
    if (e?.code !== '42P01') throw e;
    r = await query(energyOnly, p);
  }
  return Number(r.rows?.[0]?.missing) === 0;
}

// Höchstens so viele zu rettende Zeilen im Speicher (Preise/Importe einer Portion).
const KEEP_IN_MEMORY_MAX = 200_000;

// Was bleibt (Preise, Importe), kommt in gemeinsame 30-Tage-Blöcke (30.11.2026).
// Vorher legte das Zurückschreiben die Blöcke in der Länge des Speicherprofils
// wieder an („winzig“: 6 h, rund 1.460 im Jahr). Jeder Block kostet je Abfrage
// Sperren und Speicher: irgendwann scheitern dann das Löschen („out of shared
// memory“) und lange Historien-Abfragen, und die Platte läuft voll.
export const KEEP_CHUNK_INTERVAL = '30 days';
const KEEP_CHUNK_MS = 30 * 86_400_000;
// Blöcke je Transaktion: klein genug für die Sperren-Tabelle von PostgreSQL.
export const PRUNE_CHUNKS_PER_TX = 40;

/**
 * Portionen aufeinanderfolgender Blöcke (chunks: [{ fromMs, toMs }], sortiert).
 * Volle 30-Tage-Blöcke sind fertig und bleiben außen vor — außer es liegen noch
 * feine Live-Rohwerte darin (longWithFine: deren Startzeiten in ms).
 */
export function pruneGroups(chunks, { longWithFine = new Set(), max = PRUNE_CHUNKS_PER_TX } = {}) {
  const groups = [];
  let cur = null;
  for (const c of chunks) {
    if (c.toMs - c.fromMs >= KEEP_CHUNK_MS && !longWithFine.has(c.fromMs)) { cur = null; continue; }
    if (!cur || cur.n >= max) { cur = { fromMs: c.fromMs, toMs: c.toMs, n: 0 }; groups.push(cur); }
    cur.toMs = c.toMs;
    cur.n += 1;
  }
  return groups;
}

async function inTransaction(db, fn) {
  const client = typeof db.connect === 'function' ? await db.connect() : db;
  try {
    await client.query('BEGIN');
    await fn(client);
    await client.query('COMMIT');
  } catch (e) {
    await client.query('ROLLBACK').catch(() => {});
    throw e;
  } finally {
    if (client !== db) client.release?.();
  }
}

/**
 * Zurückschreiben in 30-Tage-Blöcke, nur in einer Transaktion aufrufen: die
 * normale Blocklänge gilt nach dem COMMIT wieder und nach jedem Fehler weiter.
 */
async function insertKept(client, intervalS, insert) {
  await client.query(`SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '${KEEP_CHUNK_INTERVAL}')`);
  await insert();
  await client.query(`SELECT set_chunk_time_interval('timeseries_samples', make_interval(secs => ${intervalS}))`);
}

const DROP_RANGE_SQL = "SELECT drop_chunks('timeseries_samples', newer_than => $1::timestamptz, older_than => $2::timestamptz)";

/**
 * Eine Portion in EINER Transaktion: zu behaltende Zeilen sichern, Blöcke
 * löschen, in 30-Tage-Blöcke zurückschreiben. where = null behält alle Zeilen
 * (nur zusammenlegen). Die Sperre hält Schreibzugriffe so lange an — sonst
 * ginge eine Zeile verloren, die ein Import zwischen Sichern und Löschen
 * einträgt. ONLY: ohne das würde jeder einzelne Block gesperrt. Wer länger als
 * 10 s warten müsste, bricht ab, der nächste Lauf versucht es wieder.
 */
async function rewriteGroup(db, g, range, intervalS, where) {
  const cond = where ? ` AND ${where}` : '';
  await inTransaction(db, async (client) => {
    await client.query("SET LOCAL lock_timeout = '10s'");
    await client.query('LOCK TABLE ONLY timeseries_samples IN SHARE ROW EXCLUSIVE MODE');
    // Nichts zu behalten: ohne Zwischenkopie — auf einer vollen Platte kann
    // schon die Kopie scheitern (E2E kleine Platte S4).
    const keep = await client.query(`SELECT 1 FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2${cond} LIMIT 1`, range);
    const any = (keep?.rows?.length || 0) > 0;
    if (any) {
      await client.query(`CREATE TEMP TABLE dvhub_keep_samples ON COMMIT DROP AS
        SELECT * FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2${cond}`, range);
    }
    const dropped = await client.query(DROP_RANGE_SQL, range);
    // Mehr Blöcke weg als gesichert: abbrechen, die Transaktion holt alles zurück.
    if ((dropped?.rows?.length || 0) > g.n) throw new Error(`drop_chunks: ${dropped.rows.length} statt höchstens ${g.n} Blöcke`);
    if (any) {
      await insertKept(client, intervalS, () => client.query(`INSERT INTO timeseries_samples OVERRIDING SYSTEM VALUE SELECT * FROM dvhub_keep_samples
        ON CONFLICT DO NOTHING`));
    }
  });
}

// Platz je Zeile unkomprimiert mit Index (Prod ~400 B), dreifach: Zwischenkopie, neuer Block, Schreibprotokoll.
const MERGE_BYTES_PER_ROW = 3 * 400;

/** Blöcke im Zeitraum komprimieren, die es noch nicht sind (nach dem Zurückschreiben sind sie es nie). */
async function compressRange(db, range) {
  const list = (await db.query(`SELECT format('%I.%I', chunk_schema, chunk_name) AS c FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND NOT is_compressed AND range_end > $1 AND range_start < $2`, range)).rows || [];
  for (const { c } of list) {
    try { await db.query('SELECT compress_chunk($1::regclass, if_not_compressed => true)', [c]); } catch (e) {
      if (!/already compressed/i.test(String(e?.message || ''))) throw e;   // der Hintergrundjob war schneller
    }
  }
}

async function pruneChunks(db, { iso, lowSpace = false, mergeOnly = false, compress = false, hasRoom = () => true }) {
  const dim = await db.query(`SELECT extract(epoch FROM time_interval)::bigint AS s FROM timescaledb_information.dimensions
    WHERE hypertable_name = 'timeseries_samples' AND dimension_type = 'Time'`);
  const intervalS = Number(dim.rows?.[0]?.s);
  if (!Number.isInteger(intervalS) || intervalS <= 0) throw new Error('timeseries_samples: Blocklänge unbekannt');
  const list = await db.query(`SELECT range_start, range_end FROM timescaledb_information.chunks
    WHERE hypertable_name = 'timeseries_samples' AND range_end <= $1 ORDER BY range_start`, [iso]);
  const chunks = (list.rows || []).map((c) => ({ fromMs: new Date(c.range_start).getTime(), toMs: new Date(c.range_end).getTime() }));
  const rangeOf = (g) => [new Date(g.fromMs).toISOString(), new Date(g.toMs).toISOString()];
  const hasRows = async (cond, range) => {
    const r = await db.query(`SELECT 1 FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2
      AND ${cond} LIMIT 1`, range);
    return (r.rows?.length || 0) > 0;
  };

  if (mergeOnly) {
    let merged = 0;
    for (const g of pruneGroups(chunks)) {
      const range = rangeOf(g);
      // Wo noch feine Rohwerte liegen, entscheidet allein die Aufbewahrung.
      if (g.n < 2 || await hasRows(FINE_LIVE_SQL, range)) continue;
      // Komprimierte Blöcke wachsen beim Umschreiben auf ein Vielfaches. Darum
      // vor jeder Portion den Platz prüfen und jede gleich wieder komprimieren:
      // Mehr als eine Portion liegt nie unkomprimiert da (Codex 047ae1c7, P2).
      const c = await db.query('SELECT count(*) AS n FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2', range);
      const needMb = Math.ceil(((Number(c.rows?.[0]?.n) || 0) * MERGE_BYTES_PER_ROW) / 1048576);
      if (!hasRoom(needMb)) return { before: iso, merged, stopped: 'no_space', needMb };
      await rewriteGroup(db, g, range, intervalS, null);
      merged += g.n;
      if (compress) await compressRange(db, range);
    }
    return { before: iso, merged };
  }

  const longWithFine = new Set();
  for (const c of chunks) {
    if (c.toMs - c.fromMs >= KEEP_CHUNK_MS && await hasRows(FINE_LIVE_SQL, rangeOf(c))) longWithFine.add(c.fromMs);
  }

  const out = { mode: lowSpace ? 'drop_chunks_low_space' : 'drop_chunks', before: iso, ...(lowSpace ? { kept: 0 } : {}) };
  for (const g of pruneGroups(chunks, { longWithFine })) {
    const range = rangeOf(g);
    // Ohne Rohwerte würde nur zusammengelegt. Ein einzelner Block ist schon
    // fertig, und auf einer vollen Platte wird nichts unnötig geschrieben.
    if ((lowSpace || g.n < 2) && !(await hasRows(FINE_LIVE_SQL, range))) continue;

    if (lowSpace) {
      // Platte (fast) voll (E2E kleine Platte S4): schon die Zwischenkopie in eine
      // Temp-Tabelle scheitert („could not extend file“ — Katalog). Darum: zu
      // rettende Zeilen in den Speicher lesen, Blöcke löschen (gibt Platz frei),
      // dann zurückschreiben. Löschen und Zurückschreiben nicht in EINER
      // Transaktion — der Platz kommt erst mit dem COMMIT des drop_chunks frei.
      // Scheitert das Zurückschreiben, steht es laut im Protokoll (Rückgabe
      // restoreError), und keine weitere Portion wird gelöscht.
      const kept = (await db.query(`SELECT * FROM timeseries_samples WHERE ts_utc >= $1 AND ts_utc < $2
        AND ${KEEP_ROWS_SQL} LIMIT ${KEEP_IN_MEMORY_MAX + 1}`, range)).rows || [];
      if (kept.length <= KEEP_IN_MEMORY_MAX) {
        await db.query(DROP_RANGE_SQL, range);
        out.kept += kept.length;
        if (!kept.length) continue;
        try {
          await inTransaction(db, (client) => insertKept(client, intervalS, async () => {
            const cols = Object.keys(kept[0]);
            for (let i = 0; i < kept.length; i += 1000) {
              const part = kept.slice(i, i + 1000);
              const values = part.map((_, r) => `(${cols.map((__, c) => `$${r * cols.length + c + 1}`).join(',')})`).join(',');
              await client.query(`INSERT INTO timeseries_samples (${cols.map((c) => `"${c}"`).join(',')}) OVERRIDING SYSTEM VALUE VALUES ${values}
                ON CONFLICT DO NOTHING`, part.flatMap((row) => cols.map((c) => row[c])));
            }
          }));
        } catch (e) { return { ...out, restoreError: String(e?.message || e).slice(0, 200) }; }
        continue;
      }
    }

    // drop_chunks löscht ganze Blöcke mit ALLEN Reihen — darin liegen aber auch
    // Preise (die History rechnet Erlöse daraus) und importierte Altdaten. Die
    // werden vorher gesichert und danach zurückgeschrieben; nur die 5-s-Live-
    // Rohwerte gehen. Je Portion eine Transaktion: ganz oder gar nicht.
    await rewriteGroup(db, g, range, intervalS, KEEP_ROWS_SQL);
  }
  return out;
}

/**
 * Viele kleine Blöcke ohne feine Rohwerte (Preise, Importe) zu 30-Tage-Blöcken
 * zusammenlegen. Verliert nichts und muss deshalb auf keine Nachrechnung warten
 * — im Gegenteil: mit zu vielen Blöcken scheitern deren Abfragen, und die
 * Aufbewahrung, die auf sie wartet, käme nie an die Reihe.
 * compress: neue Blöcke gleich komprimieren (nur wo Kompression geht).
 * hasRoom(needMb): reicht der Platz für die nächste Portion? false → Schluss.
 * Rückgabe { before, merged } und bei zu wenig Platz { stopped, needMb }.
 */
export async function mergeSmallChunks(db, { before, compress = false, hasRoom }) {
  return pruneChunks(db, { iso: new Date(before).toISOString(), mergeOnly: true, compress, hasRoom });
}

export async function pruneRawBefore(db, { before, timescale, lowSpace = false }) {
  const iso = new Date(before).toISOString();
  if (timescale) return pruneChunks(db, { iso, lowSpace });
  // ohne TimescaleDB: in Portionen löschen, damit nichts lange sperrt
  let rows = 0;
  for (let i = 0; i < 200; i++) {
    const d = await db.query(`DELETE FROM timeseries_samples WHERE ctid IN (
      SELECT ctid FROM timeseries_samples WHERE ${FINE_LIVE_SQL}
         AND ts_utc < $1 LIMIT 50000)`, [iso]);
    if (!d.rowCount) break;
    rows += d.rowCount;
  }
  // E2E „kleine Platte“ (24.11.): ohne VACUUM blieb der Platz gelöschter Zeilen
  // belegt und die DB wuchs weiter (957 → 1038 MB). VACUUM macht ihn für neue
  // Zeilen wieder nutzbar (keine Sperre gegen Schreiben). Ans Dateisystem geht er
  // nur mit VACUUM FULL zurück — das sperrt die Tabelle, darum nie automatisch.
  let vacuumed = false;
  if (rows > 0) {
    try { await db.query('VACUUM (ANALYZE) timeseries_samples'); vacuumed = true; } catch { /* z. B. in einer Transaktion */ }
  }
  return { mode: 'delete', before: iso, rows, vacuumed };
}
