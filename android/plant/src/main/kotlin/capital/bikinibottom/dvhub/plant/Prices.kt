// Prices.kt: Börsenpreise (Day-Ahead) und der eigene Bezugspreis. Wie Insights.swift.
//
// Quelle: GET /api/status → server.js buildCurrentStatusPayload()

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import java.time.Instant
import java.time.ZoneId

data class PricePoint(
    val start: Instant,
    val end: Instant,
    /** Börsenpreis in ct/kWh (EPEX Day-Ahead). */
    val ctKwh: Double,
    /** Eigener Bezugspreis brutto in ct/kWh (Tarif aus DVhub), falls eingerichtet. */
    val importCtKwh: Double? = null,
) {
    val seconds: Double get() = secondsBetween(start, end)

    operator fun contains(at: Instant): Boolean = at >= start && at < end
}

data class PriceStats(
    val min: PricePoint,
    val max: PricePoint,
    /** Zeitgewichtetes Mittel. */
    val average: Double,
    val negativeSlots: Int,
)

object PriceSeries {
    private const val QUARTER_MS = 900_000L

    /**
     * Preise aus `/api/status`: `epex.data`, dazu `userEnergyPricing.slots` für den eigenen
     * Bezugspreis. `ts` ist Unix-ms (Zahl) oder ISO-Text. Die Länge folgt aus dem Abstand der
     * Zeitstempel (15 oder 60 min). Über eine Lücke wird nichts gestreckt.
     */
    fun fromStatus(status: JsonElement?): List<PricePoint> {
        val importByTs = HashMap<Long, Double>()
        for (slot in status["userEnergyPricing"]["slots"].array.orEmpty()) {
            val ts = timestampMs(slot["ts"]) ?: continue
            importByTs[ts] = slot["importPriceCtKwh"].number ?: continue
        }
        // Doppelte Zeitstempel (z. B. nach dem Nachladen) zählen nur einmal.
        val raw = status["epex"]["data"].array.orEmpty().mapNotNull { row ->
            val ts = timestampMs(row["ts"]) ?: return@mapNotNull null
            val ct = row["ct_kwh"].number ?: row["eur_mwh"].number?.let { it / 10 } ?: return@mapNotNull null
            ts to ct
        }.sortedBy { it.first }.distinctBy { it.first }
        val step = typicalStepMs(raw.map { it.first })
        return raw.mapIndexed { i, (ts, ct) ->
            val next = raw.getOrNull(i + 1)?.first ?: (ts + step)
            PricePoint(
                start = Instant.ofEpochMilli(ts),
                end = Instant.ofEpochMilli(minOf(next, ts + step)),
                ctKwh = ct,
                importCtKwh = importByTs[ts],
            )
        }
    }

    internal fun timestampMs(v: JsonElement?): Long? {
        v.number?.takeIf { it > 1e11 }?.let { return it.toLong() }
        return parseIsoInstant(v.string)?.toEpochMilli()
    }

    /** Häufigster Abstand, bei Gleichstand der kürzere. Unbrauchbar oder über 60 min → 15 min. */
    internal fun typicalStepMs(ts: List<Long>): Long {
        val counts = ts.zipWithNext { a, b -> b - a }.groupingBy { it }.eachCount()
        val best = counts.entries
            .maxWithOrNull(compareBy<Map.Entry<Long, Int>> { it.value }.thenByDescending { it.key })?.key
        return best?.takeIf { it in 1..3_600_000 } ?: QUARTER_MS
    }

    /** Nur die Abschnitte eines Kalendertags. */
    fun day(points: List<PricePoint>, containing: Instant, zone: ZoneId): List<PricePoint> {
        val day = containing.localDate(zone)
        return points.filter { it.start.localDate(zone) == day }
    }

    fun stats(points: List<PricePoint>): PriceStats? {
        val low = points.minByOrNull { it.ctKwh } ?: return null
        val high = points.maxByOrNull { it.ctKwh } ?: return null
        val weight = points.sumOf { it.seconds }
        val sum = points.sumOf { it.ctKwh * it.seconds }
        return PriceStats(
            min = low,
            max = high,
            average = if (weight > 0) sum / weight else low.ctKwh,
            negativeSlots = points.count { it.ctKwh < 0 },
        )
    }

    fun current(points: List<PricePoint>, at: Instant): PricePoint? = points.firstOrNull { at in it }
}
