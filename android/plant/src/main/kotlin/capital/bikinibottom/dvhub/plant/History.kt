// History.kt: Tag, Woche, Monat und Jahr aus GET /api/history/summary. Wie Insights.swift.
//
// Quelle: history-runtime.js getSummary()

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import java.time.ZoneId
import java.util.Locale

enum class HistoryPeriod {
    DAY, WEEK, MONTH, YEAR;

    /** Wert des Parameters `view`. */
    val param: String get() = name.lowercase(Locale.ROOT)
}

data class HistoryRow(
    val key: String,
    val label: String,
    /** Ortsdatum (Mitternacht) oder Zeitpunkt der Zeile. */
    val date: Instant?,
    val values: Map<String, Double>,
) {
    /** null: Die Box hat keinen Wert geliefert. */
    fun value(key: String): Double? = values[key]
}

data class HistorySummary(
    val view: HistoryPeriod,
    val date: String,
    val kpis: Map<String, Double>,
    /** Woche/Monat: je Tag, Jahr: je Monat, Tag: je Viertelstunde (aus `charts`). */
    val rows: List<HistoryRow>,
    /** Tagesansicht: Preise je Viertelstunde (Börse, eigener Bezug). */
    val dayPrices: List<HistoryRow>,
    /** Zeitraum der Antwort (`range`), gerechnet in der Zeitzone der Box. */
    val rangeStart: Instant? = null,
    val rangeEnd: Instant? = null,
    /** Arbeitspreis des Netzbezugs. Wie im Web nur für Woche, Monat und Jahr. */
    val tariff: TariffReport? = null,
    /** Viertelstunden mit Messwerten. null: Ältere DVhub-Versionen nennen die Zahl nicht. */
    val slotCount: Int? = null,
    /** Wann die App diesen Stand bei der Anlage geholt hat; null: unbekannt. */
    val loadedAt: Instant? = null,
) {
    /**
     * Grenzen eines Tagesdiagramms, wie die Box den Tag rechnet (23 bis 25 Stunden). Nicht
     * 24 Stunden ab Mitternacht des Handys: Das kann in einer anderen Zeitzone sein.
     */
    val dayDomain: ClosedRange<Instant>?
        get() {
            val start = rangeStart ?: return null
            val end = rangeEnd ?: return null
            return if (end > start) start..end else null
        }

    fun kpi(key: String): Double? = kpis[key]

    /** Bezugskosten wie in der Web-Historie: gridCostEur, sonst importCostEur. */
    val importCostEur: Double? get() = kpis["gridCostEur"] ?: kpis["importCostEur"]
    val exportRevenueEur: Double? get() = kpis["exportRevenueEur"]

    /** Netto wie in der Web-Historie (Feld netEur der Box), sonst Erlös minus Kosten, wenn beide bekannt sind. */
    val netEur: Double?
        get() = kpis["netEur"] ?: exportRevenueEur?.let { revenue -> importCostEur?.let { revenue - it } }

    /** Autarkie: Anteil des Verbrauchs, der nicht aus dem Netz kam. */
    val autarkyPct: Double? get() = shareWithout(kpis["gridShareKwh"] ?: kpis["importKwh"], kpis["loadKwh"])

    /** Eigenverbrauchsquote: Anteil der PV-Erzeugung, der nicht eingespeist wurde. */
    val selfUsePct: Double? get() = shareWithout(kpis["solarToGridKwh"] ?: kpis["exportKwh"], kpis["pvKwh"])

    private fun shareWithout(part: Double?, total: Double?): Double? =
        if (part == null || total == null || total <= 0) null else ((1 - part / total) * 100).coerceIn(0.0, 100.0)

    companion object {
        /** `zone`: Zeitzone für die Ortsdaten der Zeilen (Woche, Monat, Jahr). */
        fun from(v: JsonElement?, view: HistoryPeriod, date: String, zone: ZoneId): HistorySummary? {
            val kpis = v["kpis"] as? JsonObject ?: return null
            val day = view == HistoryPeriod.DAY
            return HistorySummary(
                view = view,
                date = date,
                kpis = numbers(kpis),
                rows = if (day) dayRows(v["charts"]) else periodRows(v["rows"], zone),
                dayPrices = if (day) slotRows(v["charts"]["dayPriceLines"]) else emptyList(),
                rangeStart = parseIsoInstant(v["range"]["start"].string),
                rangeEnd = parseIsoInstant(v["range"]["end"].string),
                tariff = if (day) null else TariffReport.from(kpis),
                slotCount = v["meta"]["unresolved"]["slotCount"].number?.toInt(),
            )
        }

        /** Energie je Viertelstunde, dazu die Geldwerte mit demselben `ts`. Bei gleichem Namen gilt die Energie-Zeile. */
        private fun dayRows(charts: JsonElement?): List<HistoryRow> {
            val money = HashMap<String, Map<String, Double>>()
            for (row in charts["dayFinancialLines"].array.orEmpty()) {
                val ts = row["ts"].string ?: continue
                if (ts !in money) money[ts] = numbers(row as JsonObject)
            }
            return slotRows(charts["dayEnergyLines"]).map { row ->
                money[row.key]?.let { row.copy(values = it + row.values) } ?: row
            }
        }

        private fun periodRows(rows: JsonElement?, zone: ZoneId): List<HistoryRow> =
            rows.array.orEmpty().mapNotNull { row ->
                val key = row["key"].string ?: return@mapNotNull null
                HistoryRow(key, row["label"].string ?: key, localDate(key, zone), numbers(row as JsonObject))
            }

        private fun slotRows(rows: JsonElement?): List<HistoryRow> = rows.array.orEmpty().mapNotNull { row ->
            val ts = row["ts"].string ?: row["ts"].number?.toLong()?.toString() ?: return@mapNotNull null
            val at = PriceSeries.timestampMs(row["ts"])?.let(Instant::ofEpochMilli)
            HistoryRow(ts, row["label"].string ?: ts, at, numbers(row as JsonObject))
        }

        /** Nur echte Zahlen: keine Wahrheitswerte und kein Text. */
        private fun numbers(o: JsonObject): Map<String, Double> {
            val out = LinkedHashMap<String, Double>()
            for ((key, value) in o) {
                if (value.string == null && value.bool == null) value.number?.let { out[key] = it }
            }
            return out
        }

        /** „2026-11-13“, „2026-11“ oder „2026“ als Ortsdatum (Mitternacht). */
        fun localDate(key: String, zone: ZoneId): Instant? = parseDateKey(key)?.startIn(zone)

        /** Antwort auf Woche, Monat oder Jahr ohne Pro-Lizenz? */
        fun isProRequired(status: Int, body: JsonElement?): Boolean =
            status == 403 && body["error"].string == "pro_required"

        /** Parameter `date` (YYYY-MM-DD). */
        fun dateParam(at: Instant, zone: ZoneId): String = at.localDate(zone).toString()

        /** Derselbe Zeitpunkt `count` Zeiträume später (negativ: früher), nach dem Kalender gerechnet. */
        fun shift(at: Instant, view: HistoryPeriod, count: Int, zone: ZoneId): Instant {
            val local = at.atZone(zone)
            val n = count.toLong()
            return when (view) {
                HistoryPeriod.DAY -> local.plusDays(n)
                HistoryPeriod.WEEK -> local.plusWeeks(n)
                HistoryPeriod.MONTH -> local.plusMonths(n)
                HistoryPeriod.YEAR -> local.plusYears(n)
            }.toInstant()
        }
    }
}
