// HistoryFigures.kt: die Zahlenkarten der Historie, gerechnet wie die Weboberfläche
// (dvhub/public/history.js renderKpis), und der Vergleich mit dem vorigen Zeitraum. Wie
// HistoryFigures.swift.
//
// Ein Unterschied zum Web ist gewollt: Dort wird ein fehlender Wert 0, hier bleibt er null
// („–“), und mit ihm jede Zahl, die ihn braucht.

package capital.bikinibottom.dvhub.plant

import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.temporal.ChronoUnit
import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.min
import kotlin.reflect.KProperty1

typealias Figure = KProperty1<HistoryFigures, Double?>

data class HistoryFigures(
    /** `kpis` der Box oder die Summen der Zeilen eines Abschnitts. */
    internal val values: Map<String, Double>,
    /** Summe über einen Abschnitt: Was nur für den ganzen Zeitraum stimmt, fehlt dann. */
    internal val isSection: Boolean = false,
) {
    /** Ohne eine einzige Viertelstunde meldet die Box lauter Nullen: Das sind keine Messwerte. */
    constructor(s: HistorySummary) : this(if (s.slotCount == 0) emptyMap() else s.kpis)

    private fun v(key: String): Double? = values[key]
    private fun r(key: String): Double? = values[key]?.let(::round2)

    // ── Geld ────────────────────────────────────────────────────────────────

    private val importCostRaw: Double? get() = v("gridCostEur") ?: v("importCostEur")

    /** Bezahlter Netzbezug (positiv). */
    val importCostEur: Double? get() = importCostRaw?.let(::round2)
    val revenueEur: Double? get() = r("exportRevenueEur")
    val exportPvRevenueEur: Double? get() = v("exportPvRevenueEur")
    /** Schließt wie die Menge (`exportFromBatteryKwh`) einen zweiten Akku ein. */
    val exportBatteryRevenueEur: Double?
        get() = v("exportBatteryRevenueEur")?.let { round2(it + (v("exportSecondBatteryRevenueEur") ?: 0.0)) }

    /** „Netto Cashflow“: Einnahmen minus Netzbezug, ohne Gestehungskosten (`cashNetEur`). */
    val netEur: Double? get() = combine(v("exportRevenueEur"), importCostEur) { a, b -> round2(a - b) }

    /** Dasselbe ungerundet, zum Aufsummieren vieler Viertelstunden. */
    val netEurUnrounded: Double? get() = combine(v("exportRevenueEur"), importCostRaw) { a, b -> a - b }
    val avoidedEur: Double? get() = r("avoidedImportGrossEur")
    val avoidedPvEur: Double? get() = r("avoidedImportPvGrossEur")
    val avoidedBatteryEur: Double? get() = r("avoidedImportBatteryGrossEur")
    val pvCostEur: Double? get() = r("pvCostEur")
    val batteryCostEur: Double? get() = r("batteryCostEur")

    /** Gestehungskosten (positiv). */
    val generationCostEur: Double? get() = combine(v("pvCostEur"), v("batteryCostEur")) { a, b -> round2(a + b) }

    /** Gesamtbilanz (`grossReturnEur`). */
    val grossReturnEur: Double?
        get() {
            v("grossReturnEur")?.let { return round2(it) }
            val net = netEur ?: return null
            val avoided = v("avoidedImportGrossEur") ?: return null
            val pv = v("pvCostEur") ?: return null
            val battery = v("batteryCostEur") ?: return null
            return round2(net + round2(avoided - pv - battery))
        }

    // ── Energie ─────────────────────────────────────────────────────────────

    val pvKwh: Double? get() = v("pvKwh")
    val loadKwh: Double? get() = v("loadKwh")
    val importKwh: Double? get() = v("importKwh")
    val exportKwh: Double? get() = v("exportKwh")

    /** Herkunft des Verbrauchs; die drei Teile ergeben zusammen `loadKwh`. Der Akku schließt einen zweiten ein. */
    val loadFromPvKwh: Double? get() = v("pvShareKwh")
    val loadFromBatteryKwh: Double? get() = v("batteryShareKwh")?.let { round2(it + (v("secondBatteryShareKwh") ?: 0.0)) }
    val loadFromGridKwh: Double? get() = v("gridShareKwh")
    val exportFromPvKwh: Double? get() = v("solarToGridKwh")
    val exportFromBatteryKwh: Double?
        get() = v("batteryToGridKwh")?.let { round2(it + (v("secondBatteryToGridKwh") ?: 0.0)) }

    /** Wofür der Netzbezug war (`importBreakdown`): Haus, Akku und der übrige Bezug ergeben den Zählerwert. */
    data class ImportSplit(val homeKwh: Double, val batteryKwh: Double, val restKwh: Double)

    val importSplit: ImportSplit?
        get() = combine(v("importKwh"), v("gridShareKwh")) { total, share ->
            val home = min(share, total)
            val toBatteries = (v("gridToBatteryKwh") ?: 0.0) + (v("secondGridToBatteryKwh") ?: 0.0)
            val battery = max(0.0, min(toBatteries, total - home))
            ImportSplit(round2(home), round2(battery), max(0.0, round2(total - home - battery)))
        }

    /** Anteil des Verbrauchs, der nicht aus dem Netz kam. */
    val autarkyPct: Double?
        get() = combine(v("loadKwh")?.takeIf { it > 0 }, v("gridShareKwh")) { load, grid ->
            ((1 - grid / load) * 100).coerceIn(0.0, 100.0)
        }

    // ── Akku ────────────────────────────────────────────────────────────────

    val batteryChargeKwh: Double? get() = r("batteryChargeKwh")
    val batteryDischargeKwh: Double? get() = r("batteryDischargeKwh")

    /** Um wie viel der Akku am Ende voller ist als am Anfang, keine verlorene Energie. */
    val batteryStoredDeltaKwh: Double? get() = v("batteryStoredDeltaKwh")

    /** Geladen − entladen − mehr gespeichert. Ohne Ladestand am Rand unkorrigiert, wie im Web. */
    val batteryLossKwh: Double?
        get() = if (isSection) null else combine(v("batteryChargeKwh"), v("batteryDischargeKwh")) { charge, discharge ->
            round2(charge - discharge - (batteryStoredDeltaKwh ?: 0.0))
        }
    val batteryEfficiencyPct: Double?
        get() {
            if (isSection) return null
            val base = (v("batteryChargeKwh") ?: return null) - (batteryStoredDeltaKwh ?: 0.0)
            val discharge = v("batteryDischargeKwh") ?: return null
            return if (base > 0) round2(discharge / base * 100) else null
        }

    /** Was hineinging und weder verbraucht noch eingespeist noch gespeichert wurde. */
    val totalLossKwh: Double?
        get() {
            if (isSection) return null
            val input = (pvKwh ?: return null) + (importKwh ?: return null)
            val output = (loadKwh ?: return null) + (exportKwh ?: return null)
            return round2(input - output - (batteryStoredDeltaKwh ?: 0.0) - (v("secondBatteryStoredDeltaKwh") ?: 0.0))
        }
    val cycles: Double? get() = v("cycles")
    val fullLoadHours: Double? get() = v("pvFullLoadHours")

    // ── Abregelung ──────────────────────────────────────────────────────────

    val curtailedKwh: Double? get() = v("curtailedPvKwh")

    /** Viertelstunden mit negativem Preis. */
    val negativeSlots: Double? get() = v("negPriceQuarterHourCount")

    val curtailedPerHourKwh: Double?
        get() = combine(curtailedKwh, negativeSlots?.takeIf { it > 0 }) { kwh, slots -> kwh / (slots * 0.25) }
    val fullLoadQuarterHours: Double? get() = v("volllastViertelstunden")

    /** Förderverlängerung nach §51a in Monaten (nur im Jahr). */
    val extensionMonths: Double? get() = v("eegExtensionMonthsVlv")
    val meanSpotCt: Double? get() = v("avgSpotPriceCtKwh")

    /** Abgeregelte Energie, bewertet mit dem mittleren Börsenpreis des Zeitraums. */
    val curtailedValueEur: Double? get() = combine(curtailedKwh, meanSpotCt) { kwh, ct -> kwh * ct / 100 }

    /** Gibt es überhaupt etwas zu zeigen? */
    val hasCurtailment: Boolean get() = (curtailedKwh ?: 0.0) > 0.005 || (negativeSlots ?: 0.0) > 0

    // ── Direktvermarktung ───────────────────────────────────────────────────

    /** Börsenerlös und Marktprämie zusammen. */
    val dvRevenueEur: Double? get() = v("dvRevenueEur")
    val dvRevenueCt: Double? get() = v("dvRevenueCtKwh")
    val marketPremiumEur: Double? get() = v("marketPremiumEur")
    val marketPremiumCt: Double? get() = v("marketPremiumCtKwh")
    val marketValueCt: Double? get() = v("periodMarketValueCtKwh")
    val applicableValueCt: Double? get() = v("weightedApplicableValueCtKwh")

    /** Was die feste Einspeisevergütung gebracht hätte: Überschuss- bzw. Volleinspeisung. */
    val fixedSurplusEur: Double? get() = v("hypSurplusFeedInEur")
    val fixedFullEur: Double? get() = v("hypFullFeedInEur")
    val dvExcessEur: Double? get() = v("dvExcessEur")
    val dvCostEur: Double? get() = v("dvCostEur")
    val dvAdvantageEur: Double? get() = v("dvNetAdvantageEur")

    /**
     * `dvRevenueEur` schickt die Box auch ohne Direktvermarktung; erst Prämie oder Vergleich
     * machen eine Karte daraus.
     */
    val hasDirectMarketing: Boolean
        get() = dvRevenueEur != null &&
            (abs(marketPremiumEur ?: 0.0) > 0.004 || fixedFullEur != null || fixedSurplusEur != null)

    /**
     * Durchschnittlicher Satz eines Zeitraums, in dem nur die feste Einspeisevergütung galt; sonst
     * schickt die Box ihn nicht.
     */
    val fixedFeedInCt: Double? get() = v("fixedFeedInCtKwh")

    companion object {
        /** Wie `round2` im Web: kaufmännisch, für negative Zahlen gespiegelt. */
        fun round2(v: Double): Double {
            val amount = floor((abs(v) + Math.ulp(1.0)) * 100 + 0.5) / 100
            return if (v < 0 && amount != 0.0) -amount else amount
        }
    }
}

private inline fun <R> combine(a: Double?, b: Double?, f: (Double, Double) -> R): R? =
    if (a == null || b == null) null else f(a, b)

// ── Vergleich mit dem vorigen Zeitraum ──────────────────────────────────────

/**
 * Zwei gleich lange Abschnitte nebeneinander. Ein laufender Zeitraum steht nie gegen einen
 * ganzen: Verglichen werden dann nur die abgeschlossenen Viertelstunden, Tage bzw. Monate, die es
 * in beiden gibt.
 */
data class HistoryComparison(val scope: Scope, val current: HistoryFigures, val previous: HistoryFigures) {
    sealed interface Scope {
        /** Beide Zeiträume sind abgeschlossen. */
        data object Whole : Scope

        /** Laufender Tag: bis zu dieser Uhrzeit (Minuten seit Mitternacht). */
        data class UntilMinute(val minute: Int) : Scope

        /** Laufende Woche oder laufender Monat: Tage 1 bis n; laufendes Jahr: Monate 1 bis n. */
        data class First(val count: Int) : Scope
    }

    /** Unterschied einer Zahl; null, wenn sie in einem der beiden Abschnitte fehlt. */
    fun delta(figure: Figure): Double? {
        val a = figure.get(current) ?: return null
        val b = figure.get(previous) ?: return null
        // Ein Akku-Verlust mit und einer ohne Ladestand-Korrektur sind zwei verschiedene Größen.
        val needsStored = figure in setOf(
            HistoryFigures::batteryLossKwh, HistoryFigures::batteryEfficiencyPct, HistoryFigures::totalLossKwh,
        )
        if (needsStored && (current.batteryStoredDeltaKwh == null || previous.batteryStoredDeltaKwh == null)) return null
        return a - b
    }

    /** null, wenn die Zahl in einem der beiden Abschnitte fehlt. */
    fun change(figure: Figure, format: (Double) -> String): FigureChange? =
        delta(figure)?.let { FigureChange.make(figure, it, format) }

    companion object {
        /** So viel eines Zeitraums muss gemessen sein, damit ein Vergleich etwas aussagt. */
        private const val MIN_COVERAGE = 0.95

        /**
         * null: Es gibt keinen ehrlichen Vergleich (noch nichts abgeschlossen, Lücken, anderer Zeitraum).
         * Abgeschlossen ist, was es schon war, als die Zahlen geholt wurden (`current.loadedAt`), nicht erst jetzt.
         */
        fun make(current: HistorySummary, previous: HistorySummary, now: Instant, zone: ZoneId): HistoryComparison? {
            if (current.view != previous.view) return null
            val now = current.loadedAt?.let { minOf(it, now) } ?: now
            val a = current.interval(zone) ?: return null
            val b = previous.interval(zone) ?: return null
            if (b.endInclusive != a.start || a.start > now) return null
            // Hat eine Seite zu große Lücken, wäre schon die Summe falsch.
            if (!covered(previous, b.start, b.endInclusive) || !covered(current, a.start, minOf(now, a.endInclusive))) {
                return null
            }
            if (now >= a.endInclusive) {
                if (current.kpis.isEmpty() || previous.kpis.isEmpty()) return null
                return HistoryComparison(Scope.Whole, HistoryFigures(current), HistoryFigures(previous))
            }
            return if (current.view == HistoryPeriod.DAY) day(current, previous, now, zone)
            else rows(current, previous, now, zone)
        }

        private fun covered(s: HistorySummary, start: Instant, end: Instant): Boolean {
            // Ältere Versionen nennen die Zahl nicht: Dann zählen nur die Zeilen.
            val slots = s.slotCount ?: return true
            val expected = floor(secondsBetween(start, end) / EnergyDay.SLOT_SECONDS)
            return expected < 1 || slots >= expected * MIN_COVERAGE
        }

        /** Laufender Tag: abgeschlossene Viertelstunden, je Uhrzeit nur, wenn beide Tage sie haben. */
        private fun day(cur: HistorySummary, prev: HistorySummary, now: Instant, zone: ZoneId): HistoryComparison? {
            fun byMinute(rows: List<HistoryRow>): Map<Int, HistoryRow> = rows
                .filter { it.date != null }
                .distinctBy { row -> row.date!!.atZone(zone).let { it.hour * 60 + it.minute } }
                .associateBy { row -> row.date!!.atZone(zone).let { it.hour * 60 + it.minute } }

            val done = byMinute(cur.rows).filterValues { it.date!!.plusSeconds(EnergyDay.SLOT_SECONDS) <= now }
            val before = byMinute(prev.rows)
            val last = done.keys.maxOrNull() ?: return null
            val common = done.keys.filter { it in before }
            if (common.size < (last + 15) / 15 * MIN_COVERAGE) return null
            return HistoryComparison(
                Scope.UntilMinute(last + 15), sum(common.map(done::getValue)), sum(common.map(before::getValue)),
            )
        }

        /** Laufende Woche, laufender Monat, laufendes Jahr: abgeschlossene Tage bzw. Monate. */
        private fun rows(cur: HistorySummary, prev: HistorySummary, now: Instant, zone: ZoneId): HistoryComparison? {
            val unit = if (cur.view == HistoryPeriod.YEAR) ChronoUnit.MONTHS else ChronoUnit.DAYS
            fun byPosition(s: HistorySummary, closedOnly: Boolean): Map<Int, HistoryRow> {
                val start = s.dates()?.first ?: return emptyMap()
                val out = HashMap<Int, HistoryRow>()
                for (row in s.rows) {
                    val date = parseDateKey(row.key) ?: continue
                    val n = unit.between(start, date).toInt() + 1
                    if (n < 1 || closedOnly && date.plus(1, unit).startIn(zone) > now) continue
                    if (n !in out) out[n] = row
                }
                return out
            }

            val done = byPosition(cur, closedOnly = true)
            val before = byPosition(prev, closedOnly = false)
            // Von vorn lückenlos: „1.–21.“ stimmt nur, wenn kein Tag dazwischen fehlt.
            var n = 0
            while (n + 1 in done && n + 1 in before) n++
            if (n == 0) return null
            // Bricht es ab, obwohl beide Seiten weitergehen müssten, fehlt ein Tag.
            val previousLength = prev.dates()?.let { (first, end) -> unit.between(first, end).toInt() } ?: 0
            if (n < min(done.keys.max(), previousLength)) return null
            return HistoryComparison(
                Scope.First(n), sum((1..n).map(done::getValue)), sum((1..n).map(before::getValue)),
            )
        }

        /**
         * Summe je Feld, nur wenn jede Zeile es hat. Sätze (ct/kWh, Stunden je kWp) lassen sich
         * nicht summieren.
         */
        private fun sum(rows: List<HistoryRow>): HistoryFigures {
            val out = HashMap<String, Double>()
            for (key in rows.firstOrNull()?.values?.keys.orEmpty()) {
                val summable = key.endsWith("Kwh") && !key.endsWith("CtKwh") || key.endsWith("Eur") || key == "cycles"
                if (!summable) continue
                val values = rows.mapNotNull { it.value(key) }
                if (values.size == rows.size) out[key] = values.sum()
            }
            return HistoryFigures(out, isSection = true)
        }
    }
}

/** Erster Tag und der Tag nach dem letzten. Wochen beginnen wie auf der Box am Montag. */
internal fun HistorySummary.dates(): Pair<LocalDate, LocalDate>? {
    val date = parseDateKey(date) ?: return null
    return when (view) {
        HistoryPeriod.DAY -> date to date.plusDays(1)
        HistoryPeriod.WEEK -> date.minusDays(date.dayOfWeek.value - 1L).let { it to it.plusWeeks(1) }
        HistoryPeriod.MONTH -> date.withDayOfMonth(1).let { it to it.plusMonths(1) }
        HistoryPeriod.YEAR -> date.withDayOfYear(1).let { it to it.plusYears(1) }
    }
}

private fun HistorySummary.interval(zone: ZoneId): ClosedRange<Instant>? =
    dates()?.let { (first, end) -> first.startIn(zone)..end.startIn(zone) }
