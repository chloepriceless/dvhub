// EnergyDay.kt: Energie je Viertelstunde (Balken im Markt und Leitstand) und Tagesenergie
// aus Leistungsreihen. Wie Insights.swift und Control.swift.

package capital.bikinibottom.dvhub.plant

import java.time.Instant
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/** Wer im Verlauf vorkommt: über der Nulllinie als Quelle, darunter als Ziel. */
enum class EnergyParty { SOLAR, BATTERY, GRID, HOME }

/**
 * Ein Abschnitt eines gestapelten Balkens in kW (Mittel der Viertelstunde). Quellen wachsen
 * von null nach oben, Ziele von null nach unten.
 */
data class EnergyBar(
    val start: Instant,
    val end: Instant,
    val party: EnergyParty,
    val isSource: Boolean,
    val fromKw: Double,
    val toKw: Double,
) {
    val id: String get() = "${start.toEpochMilli()}-$party-$isSource"
}

/**
 * Die sieben Energieflüsse einer Viertelstunde (kWh), dieselben wie im Leitstand (app.js,
 * „Realised energy as stacked bars“). Fürs Handy nach Quelle und Ziel zusammengefasst: Was oben
 * hineingeht, kommt unten heraus. null heißt: nicht gemeldet.
 */
data class EnergySlot(
    val start: Instant,
    val end: Instant,
    val solarToHomeKwh: Double? = null,
    val solarToBatteryKwh: Double? = null,
    val solarToGridKwh: Double? = null,
    val batteryToHomeKwh: Double? = null,
    val batteryToGridKwh: Double? = null,
    val gridToHomeKwh: Double? = null,
    val gridToBatteryKwh: Double? = null,
) {
    operator fun contains(at: Instant): Boolean = at >= start && at < end

    /** Was eine Seite als Quelle abgegeben hat (das Haus gibt nichts ab). Summe der gemeldeten Flüsse. */
    fun sourceKwh(party: EnergyParty): Double? = when (party) {
        EnergyParty.SOLAR -> sumKnown(solarToHomeKwh, solarToBatteryKwh, solarToGridKwh)
        EnergyParty.BATTERY -> sumKnown(batteryToHomeKwh, batteryToGridKwh)
        EnergyParty.GRID -> sumKnown(gridToHomeKwh, gridToBatteryKwh)
        EnergyParty.HOME -> 0.0
    }

    /** Was bei einer Seite angekommen ist (in die PV fließt nichts). Summe der gemeldeten Flüsse. */
    fun sinkKwh(party: EnergyParty): Double? = when (party) {
        EnergyParty.SOLAR -> 0.0
        EnergyParty.BATTERY -> sumKnown(solarToBatteryKwh, gridToBatteryKwh)
        EnergyParty.GRID -> sumKnown(solarToGridKwh, batteryToGridKwh)
        EnergyParty.HOME -> sumKnown(solarToHomeKwh, batteryToHomeKwh, gridToHomeKwh)
    }

    /** kWh in dieser Zeit → mittlere Leistung in kW (Viertelstunde × 4, wie im Leitstand). */
    fun kw(kwh: Double): Double {
        val hours = secondsBetween(start, end) / 3600
        return if (hours > 0) kwh / hours else 0.0
    }

    /** Akku netto in kW: + lädt, − entlädt. Nur wenn beide Seiten gemeldet sind. */
    val batteryNetKw: Double? get() = netKw(sinkKwh(EnergyParty.BATTERY), sourceKwh(EnergyParty.BATTERY))

    /** Netz netto in kW: + Bezug, − Einspeisung. Nur wenn beide Seiten gemeldet sind. */
    val gridNetKw: Double? get() = netKw(sourceKwh(EnergyParty.GRID), sinkKwh(EnergyParty.GRID))

    private fun netKw(plus: Double?, minus: Double?): Double? =
        if (plus == null || minus == null) null else kw(plus - minus)

    /** Gestapelte Abschnitte. Leere und nicht gemeldete Anteile fehlen. */
    val bars: List<EnergyBar>
        get() = stack(SOURCE_ORDER, isSource = true, direction = 1, ::sourceKwh) +
            stack(SINK_ORDER, isSource = false, direction = -1, ::sinkKwh)

    private fun stack(
        order: List<EnergyParty>,
        isSource: Boolean,
        direction: Int,
        kwh: (EnergyParty) -> Double?,
    ): List<EnergyBar> {
        var edge = 0.0
        return order.mapNotNull { party ->
            val value = kwh(party)?.let(::kw)?.takeIf { it > 0 } ?: return@mapNotNull null
            val from = edge
            edge += direction * value
            EnergyBar(start, end, party, isSource, from, edge)
        }
    }

    companion object {
        /** Feste Reihenfolge der Stapel, von der Nulllinie weg. */
        val SOURCE_ORDER = listOf(EnergyParty.SOLAR, EnergyParty.BATTERY, EnergyParty.GRID)
        val SINK_ORDER = listOf(EnergyParty.HOME, EnergyParty.BATTERY, EnergyParty.GRID)
    }
}

/** Summen über die gezeigten Viertelstunden in kWh. null: Keine hat diesen Wert gemeldet. */
data class EnergyTotals(
    val solarKwh: Double?,
    val homeKwh: Double?,
    val importKwh: Double?,
    val exportKwh: Double?,
    val batteryChargeKwh: Double?,
    val batteryDischargeKwh: Double?,
)

/** Größter Ausschlag nach unten und oben in kW (beide positiv), für eine ruhige, feste Achse. */
data class EnergyExtent(val downKw: Double, val upKw: Double)

object EnergyDay {
    /**
     * Die Box bildet die Tages-Historie immer in Viertelstunden (history-runtime.js,
     * SLOT_BUCKET_SECONDS). Viertelstunden ohne Messwerte fehlen in der Antwort. Der Abstand der
     * Zeilen sagt also nichts über ihre Länge.
     */
    const val SLOT_SECONDS = 900L

    /**
     * Viertelstunden der Tages-Historie mit Beginn in `from` bis vor `to` und vor `now`. Zeilen
     * ohne Zeitstempel fallen weg, fehlende Viertelstunden bleiben Lücken. Ein zweiter Akku
     * (`second…`, zusätzlich zum ersten) zählt zum Akku. Negative Anteile zählen als 0,
     * fehlende und unlesbare bleiben null.
     */
    fun slots(summary: HistorySummary, from: Instant, to: Instant, now: Instant): List<EnergySlot> {
        if (summary.view != HistoryPeriod.DAY) return emptyList()
        return summary.rows
            .mapNotNull { row -> row.date?.let { it to row } }
            .filter { (at, _) -> at >= from && at < to && at < now }
            .sortedBy { it.first }
            .distinctBy { it.first }
            .map { (at, row) -> slot(at, row) }
    }

    private fun slot(at: Instant, row: HistoryRow): EnergySlot {
        fun kwh(vararg keys: String): Double? =
            sumKnown(*Array(keys.size) { i -> row.value(keys[i])?.let { max(0.0, it) } })
        return EnergySlot(
            start = at,
            end = at.plusSeconds(SLOT_SECONDS),
            solarToHomeKwh = kwh("solarDirectUseKwh"),
            solarToBatteryKwh = kwh("solarToBatteryKwh", "secondSolarToBatteryKwh"),
            solarToGridKwh = kwh("solarToGridKwh"),
            batteryToHomeKwh = kwh("batteryDirectUseKwh", "secondBatteryDirectUseKwh"),
            batteryToGridKwh = kwh("batteryToGridKwh", "secondBatteryToGridKwh"),
            gridToHomeKwh = kwh("gridDirectUseKwh"),
            gridToBatteryKwh = kwh("gridToBatteryKwh", "secondGridToBatteryKwh"),
        )
    }

    /** Gibt es überhaupt einen Fluss? Sonst nichts zeichnen. */
    fun hasFlows(slots: List<EnergySlot>): Boolean = slots.any { it.bars.isNotEmpty() }

    fun totals(slots: List<EnergySlot>): EnergyTotals {
        fun sum(kwh: (EnergySlot) -> Double?): Double? = slots.mapNotNull(kwh).takeIf { it.isNotEmpty() }?.sum()
        return EnergyTotals(
            solarKwh = sum { it.sourceKwh(EnergyParty.SOLAR) },
            homeKwh = sum { it.sinkKwh(EnergyParty.HOME) },
            importKwh = sum { it.sourceKwh(EnergyParty.GRID) },
            exportKwh = sum { it.sinkKwh(EnergyParty.GRID) },
            batteryChargeKwh = sum { it.sinkKwh(EnergyParty.BATTERY) },
            batteryDischargeKwh = sum { it.sourceKwh(EnergyParty.BATTERY) },
        )
    }

    fun extentKw(slots: List<EnergySlot>): EnergyExtent {
        val ends = slots.flatMap { it.bars }.map { it.toKw }
        return EnergyExtent(
            downKw = max(0.0, -(ends.minOrNull() ?: 0.0)),
            upKw = max(0.0, ends.maxOrNull() ?: 0.0),
        )
    }
}

// ── Tagesenergie aus Leistungsreihen ────────────────────────────────────────

data class PowerSample(val at: Instant, val watts: Double)

/** Energie und Spitze eines Tages aus einer Leistungsreihe (W, 5-Minuten-Mittel). */
data class DayEnergy(val kwh: Double, val peakW: Double, val peakAt: Instant) {
    companion object {
        private const val DEFAULT_STEP = 300.0

        /**
         * Verlauf und Spitze von heute, aber nur, wenn sie zum Zählerwert passen. Beide messen
         * unabhängig. Bei einem Widerspruch oder ohne Zählerwert zeigt die App keinen Verlauf.
         * Erlaubt sind 0,5 kWh oder 20 % und dazu zehn Minuten Spitzenleistung: So weit können
         * die beiden Abrufe auseinanderliegen. Der Tageswert selbst kommt immer vom Zähler.
         */
        fun matchingMeter(samples: List<PowerSample>, meterKwh: Double?): DayEnergy? {
            if (meterKwh == null) return null
            val course = from(samples) ?: return null
            val tolerance = max(0.5, 0.2 * max(meterKwh, course.kwh)) + course.peakW / 1000 / 6
            return course.takeIf { abs(it.kwh - meterKwh) <= tolerance }
        }

        /**
         * Jeder Messwert gilt bis zum nächsten, höchstens `maxGapSeconds` lang: Eine Lücke im
         * Verlauf ist keine durchgehende Leistung. Der letzte zählt mit dem kürzesten Abstand.
         * Negative Werte zählen nicht.
         */
        fun from(samples: List<PowerSample>, maxGapSeconds: Double = 1800.0): DayEnergy? {
            val points = samples.filter { it.watts.isFinite() }.sortedBy { it.at }
            val first = points.firstOrNull() ?: return null
            val gaps = points.zipWithNext { a, b -> secondsBetween(a.at, b.at) }
            val lastStep = gaps.filter { it > 0 }.minOrNull()?.let { min(it, maxGapSeconds) } ?: DEFAULT_STEP
            val wattHours = points.indices.sumOf { i ->
                val seconds = gaps.getOrNull(i)?.let { min(it, maxGapSeconds) } ?: lastStep
                max(0.0, points[i].watts) * seconds / 3600
            }
            val peak = points.maxByOrNull { max(0.0, it.watts) } ?: first
            return DayEnergy(wattHours / 1000, max(0.0, peak.watts), peak.at)
        }
    }
}
