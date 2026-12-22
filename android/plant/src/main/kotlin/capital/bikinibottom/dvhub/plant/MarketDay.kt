// MarketDay.kt: die Tage der Marktansicht, fest (Börse) oder Prognose. Wie Market.swift.

package capital.bikinibottom.dvhub.plant

import java.time.Instant
import kotlin.math.max
import kotlin.math.min

/** Spanne in ct/kWh. */
data class CtRange(val low: Double, val high: Double)

data class MarketDay(
    val key: String,
    val date: Instant,
    val known: ResidualOutlook.KnownDay? = null,
    val forecast: ResidualOutlook.Day? = null,
    /**
     * Preise der Börse (nur feste Tage): Viertelstunden aus /api/prices, ersatzweise die festen
     * Stunden der Prognose-Antwort.
     */
    val slots: List<PricePoint> = emptyList(),
    /**
     * Die `slots` stammen aus der Prognose-Antwort. Sie können lückenhaft sein und sind oft
     * Stundenmittel. Tagesmittel und Spanne kommen dann aus den Tageswerten des Servers.
     */
    val slotsAreFallback: Boolean = false,
    /** Lage des Tagesmittels im üblichen Bereich: 0 = P20, 1 = P80, sonst außerhalb. Nur Darstellung. */
    val position: Double? = null,
    /** Die Schwellen dazu in ct/kWh, wenn die Prognose sie liefert. */
    val p20Ct: Double? = null,
    val p80Ct: Double? = null,
    /**
     * Ampel. Prognosetage tragen die Einstufung der Schnittstelle unverändert. Feste Börsentage
     * (heute, morgen) stuft sie nicht ein. Für sie gilt dieselbe Regel, angewandt auf das echte
     * Tagesmittel der Börse. Ohne Schwellen: keine Ampel.
     */
    val priceClass: PriceClass? = null,
) {
    /** Die Einstufung ist aus Börsenpreisen abgeleitet, nicht aus der Prognose. */
    val classFromExchange: Boolean get() = forecast == null && priceClass != null

    /** Wo im üblichen Bereich das Tagesmittel liegt (Farbe, Text und Ampel). */
    val zone: PriceBandZone? get() = position?.let(PriceBandZone::at)

    val isFixed: Boolean get() = forecast == null

    val meanCt: Double?
        get() = when {
            forecast != null -> forecast.band.p50
            slotsAreFallback && known != null -> known.meanCt
            else -> PriceSeries.stats(slots)?.average ?: known?.meanCt
        }

    /** Band der Prognose bzw. Tagestief bis Tageshoch. */
    val rangeCt: CtRange?
        get() {
            if (forecast != null) return CtRange(forecast.band.p10, forecast.band.p90)
            val fromServer = known?.minCt?.let { low -> known.maxCt?.let { high -> CtRange(low, high) } }
            val fromSlots = PriceSeries.stats(slots)?.let { CtRange(it.min.ctKwh, it.max.ctKwh) }
            return if (slotsAreFallback) fromServer ?: fromSlots else fromSlots ?: fromServer
        }

    /** Länge eines Preisabschnitts in Sekunden (900 = Viertelstunde, 3600 = Stunde). */
    val slotSeconds: Double? get() = slots.map { it.seconds }.filter { it > 0 }.minOrNull()

    /**
     * Die Ersatzpreise decken den Börsentag nicht ganz ab. Gemessen wird an seiner echten Länge
     * in deutscher Zeit (23, 24 oder 25 Stunden).
     */
    val slotsIncomplete: Boolean
        get() {
            if (!slotsAreFallback) return false
            val start = MarketTime.startOfDay(date)
            val end = MarketTime.dayEnd(date)
            val covered = slots.sumOf { max(0.0, secondsBetween(maxOf(it.start, start), minOf(it.end, end))) }
            return covered < secondsBetween(start, end) - 1
        }

    companion object {
        /**
         * Heute, morgen (sobald fest) und die Prognosetage. `prices` liefert die Viertelstunden
         * von /api/prices für den Tag, der zu diesem Zeitpunkt beginnt.
         */
        fun build(
            today: Instant,
            tomorrow: Instant,
            prices: (Instant) -> List<PricePoint>,
            outlook: ResidualOutlook?,
        ): List<MarketDay> {
            val days = LinkedHashMap<String, MarketDay>()
            for (date in listOf(today, tomorrow)) {
                val slots = prices(date)
                val key = MarketTime.key(date)
                if (slots.isNotEmpty()) days[key] = MarketDay(key, date, slots = slots)
            }
            val todayKey = MarketTime.key(today)
            for (known in outlook?.knownDays.orEmpty().filter { it.key >= todayKey }) {
                val day = (days[known.key] ?: MarketDay(known.key, known.date)).copy(known = known)
                days[known.key] = if (day.slots.isNotEmpty()) day else {
                    val fallback = fallbackSlots(outlook?.hoursOf(known.key).orEmpty())
                    day.copy(slots = fallback, slotsAreFallback = fallback.isNotEmpty())
                }
            }
            for (forecast in outlook?.days.orEmpty().filter { it.key >= todayKey }) {
                if (forecast.key !in days) days[forecast.key] = MarketDay(forecast.key, forecast.date, forecast = forecast)
            }
            return days.values.sortedBy { it.date }.map { it.rated(outlook) }
        }

        private fun MarketDay.rated(outlook: ResidualOutlook?): MarketDay {
            val thresholds = outlook?.thresholds(forecast)
            val position = meanCt?.let { outlook?.position(it, forecast) }
            return copy(
                p20Ct = thresholds?.p20,
                p80Ct = thresholds?.p80,
                position = position,
                // Prognosetag ohne Einstufung der Schnittstelle: Die Ampel bleibt aus.
                priceClass = if (forecast != null) forecast.priceClass else position?.let(PriceClass::at),
            )
        }

        /**
         * Feste Preise der Prognose-Antwort als Abschnitte. Die Börse kennt Stunden und
         * Viertelstunden. Liegen zwei Werte weniger als eine Stunde auseinander, sind es
         * Viertelstunden. Ein Abstand von 30 oder 45 Minuten ist dann eine Lücke.
         */
        internal fun fallbackSlots(hours: List<ResidualOutlook.Hour>): List<PricePoint> {
            val known = hours.filter { it.knownCt != null }.sortedBy { it.start }
            val gap = known.zipWithNext { a, b -> secondsBetween(a.start, b.start) }.filter { it > 0 }.minOrNull()
            val step = if (gap == null || gap >= 3600) 3600.0 else min(900.0, gap)
            return known.mapNotNull { hour ->
                hour.knownCt?.let { PricePoint(hour.start, hour.start.plusSec(step), ctKwh = it) }
            }
        }
    }
}

/**
 * Lage eines Tagesmittels im üblichen Bereich (P20 … P80) in fünf Stufen. Nur Darstellung,
 * keine zweite Einstufung.
 */
enum class PriceBandZone {
    /** Unter P20. */
    BELOW,

    /** Im Bereich: unteres Drittel, Mitte, oberes Drittel. */
    LOW, MIDDLE, HIGH,

    /** Über P80. */
    ABOVE;

    companion object {
        fun at(position: Double): PriceBandZone = when {
            position < 0 -> BELOW
            position > 1 -> ABOVE
            position < 1.0 / 3 -> LOW
            position > 2.0 / 3 -> HIGH
            else -> MIDDLE
        }
    }
}
