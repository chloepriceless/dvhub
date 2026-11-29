// Market.kt: Day-Ahead-Preise und die Preisprognose der nächsten Tage von dvhub.online,
// tolerant gelesen. Wie Market.swift.
//
// Schema: https://dvhub.online/openapi.json (Stand 13.11.2026). Die App ruft diese Dienste
// direkt per HTTPS ab, nicht über die Box. Preise kommen in EUR/MWh, die Oberfläche zeigt
// ct/kWh (÷ 10).

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import kotlinx.serialization.json.JsonElement
import java.time.Instant
import java.time.ZoneId
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

// ── Marktzeit ───────────────────────────────────────────────────────────────

/**
 * Die Börse (Gebotszone DE-LU) rechnet in deutscher Ortszeit. Tagesgrenzen folgen ihr, nicht
 * der Zeitzone des Handys.
 */
object MarketTime {
    val zone: ZoneId = ZoneId.of("Europe/Berlin")

    /** „2026-11-15“ → Mitternacht deutscher Zeit. */
    fun day(key: String): Instant? = if (key.length == 10) parseDateKey(key)?.startIn(zone) else null

    fun key(at: Instant): String = at.localDate(zone).toString()

    fun startOfDay(at: Instant): Instant = at.localDate(zone).startIn(zone)

    /** Beginn des Folgetags. Nicht „+ 24 h“: Tage mit Zeitumstellung haben 23 oder 25 Stunden. */
    fun dayEnd(at: Instant): Instant = at.localDate(zone).plusDays(1).startIn(zone)
}

// ── Day-Ahead-Preise (/api/prices) ──────────────────────────────────────────

data class PriceWindow(val start: Instant, val end: Instant, val averageCt: Double)

object OnlinePrices {
    /**
     * `data[]` mit `ts` (ISO) und `price` (EUR/MWh). Reihenfolge und doppelte Zeitstempel sind
     * egal. Die Länge folgt aus `resolution`, sonst aus dem Abstand.
     */
    fun parse(v: JsonElement?): List<PricePoint> {
        class Raw(val at: Instant, val eurMwh: Double, val seconds: Double?)

        val raw = v["data"].array.orEmpty().mapNotNull { row ->
            Raw(
                at = parseIsoInstant(row["ts"].string) ?: return@mapNotNull null,
                eurMwh = row["price"].number ?: return@mapNotNull null,
                seconds = when (row["resolution"].string) {
                    "15min" -> 900.0
                    "60min", "1h", "hour" -> 3600.0
                    else -> null
                },
            )
        }.sortedBy { it.at }.distinctBy { it.at }
        val step = PriceSeries.typicalStepMs(raw.map { it.at.toEpochMilli() }) / 1000.0
        return raw.mapIndexed { i, r ->
            val own = r.seconds ?: step
            val seconds = raw.getOrNull(i + 1)?.let { min(own, secondsBetween(r.at, it.at)) } ?: own
            PricePoint(r.at, r.at.plusSec(seconds), ctKwh = r.eurMwh / 10)
        }
    }

    /** Abschnitte des Börsentags, in dem `at` liegt (deutsche Ortszeit). */
    fun day(points: List<PricePoint>, at: Instant): List<PricePoint> {
        val start = MarketTime.startOfDay(at)
        val end = MarketTime.dayEnd(at)
        return points.filter { it.start >= start && it.start < end }
    }

    /** Günstigstes bzw. teuerstes lückenloses Fenster von `hours` Stunden. */
    fun window(points: List<PricePoint>, hours: Double, cheapest: Boolean): PriceWindow? {
        val step = points.firstOrNull()?.seconds?.takeIf { it > 0 } ?: return null
        val n = max(1, rounded(hours * 3600 / step).toInt())
        if (points.size < n) return null
        var best: Pair<Int, Double>? = null
        var sum = points.take(n).sumOf { it.ctKwh }
        for (i in 0..points.size - n) {
            if (i > 0) sum += points[i + n - 1].ctKwh - points[i - 1].ctKwh
            if (abs(secondsBetween(points[i].start, points[i + n - 1].end) - n * step) >= 1) continue
            val known = best
            if (known == null || (if (cheapest) sum < known.second else sum > known.second)) best = i to sum
        }
        return best?.let { (i, total) -> PriceWindow(points[i].start, points[i + n - 1].end, total / n) }
    }
}

// ── Residuallast-Frühwarnung (/v1/residual-load/outlook) ────────────────────

/** Einstufung eines Tages. `id` ist der Wert der Schnittstelle. */
enum class PriceClass(val id: String) {
    CHEAP("guenstig"), NORMAL("normal"), EXPENSIVE("teuer");

    val title: String
        get() = when (this) {
            CHEAP -> tr("günstig")
            NORMAL -> tr("normal")
            EXPENSIVE -> tr("teuer")
        }

    companion object {
        fun from(id: String?): PriceClass? = entries.firstOrNull { it.id == id }

        /**
         * Regel der Schnittstelle für eine Lage: Tagesmittel unter der unteren Schwelle (P20)
         * günstig, über der oberen (P80) teuer, sonst normal.
         */
        fun at(position: Double): PriceClass = when {
            position < 0 -> CHEAP
            position > 1 -> EXPENSIVE
            else -> NORMAL
        }
    }
}

/** Preise in ct/kWh (Börse, ohne Netzentgelte, Steuern und Abgaben). */
data class ResidualOutlook(
    val issuedAt: Instant? = null,
    val weatherRun: Instant? = null,
    val serverStale: Boolean = false,
    val modelVersion: String? = null,
    val method: String? = null,
    val disclaimer: String? = null,
    val classificationRule: String? = null,
    val priceLevelBasis: String? = null,
    val attribution: String? = null,
    val days: List<Day> = emptyList(),
    val knownDays: List<KnownDay> = emptyList(),
    /** Feste und geschätzte Stunden, nach Zeit geordnet. */
    val hours: List<Hour> = emptyList(),
    val sources: List<Source> = emptyList(),
) {
    data class Band(val p10: Double, val p50: Double, val p90: Double)

    /** Schwellen der Einstufung: 20-%- und 80-%-Quantil der letzten 28 Tage. */
    data class Thresholds(val p20: Double, val p80: Double)

    /** Prognosetag. */
    data class Day(
        val key: String,
        val date: Instant,
        val leadDays: Int?,
        val band: Band,
        val minHourCt: Double?,
        val maxHourCt: Double?,
        val priceClass: PriceClass?,
        val p20Ct: Double?,
        val p80Ct: Double?,
        val windGw: Double?,
        val solarGw: Double?,
        val residualMinGw: Double?,
        val residualMeanGw: Double?,
        val residualMaxGw: Double?,
        val backtestMaeCt: Double?,
    ) {
        internal val thresholds: Thresholds?
            get() = if (p20Ct == null || p80Ct == null) null else Thresholds(p20Ct, p80Ct)
    }

    /** Tag mit festen Day-Ahead-Preisen, daneben die frühere Prognose. */
    data class KnownDay(
        val key: String,
        val date: Instant,
        val meanCt: Double,
        val minCt: Double?,
        val maxCt: Double?,
        val earlierP50Ct: Double?,
        val earlierClass: PriceClass?,
        val earlierLeadDays: Int?,
    )

    data class Hour(
        val start: Instant,
        /** null: Stunde mit festem Börsenpreis (dann `knownCt`). */
        val band: Band? = null,
        val knownCt: Double? = null,
        /** Frühere Prognose für eine inzwischen feste Stunde. */
        val earlierP50Ct: Double? = null,
        val residualGw: Double? = null,
        val windGw: Double? = null,
        val solarGw: Double? = null,
        val loadGw: Double? = null,
    ) {
        /** Fester Preis, sonst die Mitte der Prognose. */
        val ct: Double? get() = knownCt ?: band?.p50
    }

    data class Source(val name: String, val url: String?, val license: String?)

    /** Wie auf der Webseite: älter als 18 Stunden oder ohne Ausgabezeit gilt als überholt. */
    fun isStale(now: Instant): Boolean =
        serverStale || issuedAt == null || secondsBetween(issuedAt, now) > 18 * 3600

    /** Stunden eines Börsentags („2026-11-15“). */
    fun hoursOf(key: String): List<Hour> {
        val start = MarketTime.day(key) ?: return emptyList()
        val end = MarketTime.dayEnd(start)
        return hours.filter { it.start >= start && it.start < end }
    }

    /** Die `count` günstigsten bzw. teuersten Stunden eines Tages, nach Zeit geordnet (▼/▲). */
    fun extremeHours(key: String, count: Int = 4, cheapest: Boolean): List<Hour> {
        val priced = hoursOf(key).mapNotNull { hour -> hour.ct?.let { it to hour } }
        val sorted = if (cheapest) priced.sortedBy { it.first } else priced.sortedByDescending { it.first }
        return sorted.take(count).map { it.second }.sortedBy { it.start }
    }

    /**
     * Lage eines Tagesmittels zwischen den Schwellen (P20 = 0, P80 = 1, sonst außerhalb). Nur
     * zur Darstellung: Die Einstufung bleibt `Day.priceClass`.
     */
    fun position(meanCt: Double, day: Day? = null): Double? =
        thresholds(day)?.let { (meanCt - it.p20) / (it.p80 - it.p20) }

    /** Schwellen des Tages selbst, sonst die des ersten Prognosetags, der welche hat. */
    fun thresholds(day: Day? = null): Thresholds? =
        (day?.thresholds ?: days.firstNotNullOfOrNull { it.thresholds })?.takeIf { it.p80 > it.p20 }

    /** Nächster als teuer eingestufter Prognosetag (Frühwarnung). */
    val nextExpensiveDay: Day? get() = days.firstOrNull { it.priceClass == PriceClass.EXPENSIVE }
    val nextCheapDay: Day? get() = days.firstOrNull { it.priceClass == PriceClass.CHEAP }

    companion object {
        fun from(v: JsonElement?): ResidualOutlook? {
            val days = v["days"].array ?: return null
            val known = v["known_days"].array.orEmpty()
            // Feste Stunden gehen vor: Eine Prognose für dieselbe Stunde fällt weg.
            val hours = HashMap<Instant, Hour>()
            for (day in known.filter { knownDay(it) != null }) {
                for (hour in knownHours(day)) hours[hour.start] = hour
            }
            for (row in v["hours"].array.orEmpty()) {
                val at = parseIsoInstant(row["ts"].string) ?: continue
                if (at !in hours) hours[at] = forecastHour(at, row)
            }
            return ResidualOutlook(
                issuedAt = parseIsoInstant(v["issued_at"].string),
                weatherRun = parseIsoInstant(v["weather_run_utc"].string),
                serverStale = v["stale"].bool ?: false,
                modelVersion = v["model_version"].string,
                method = v["method"].string,
                disclaimer = v["disclaimer"].string,
                classificationRule = v["classification_rule"].string,
                priceLevelBasis = v["price_level_basis"].string,
                attribution = v["attribution"].string,
                days = days.mapNotNull(::forecastDay).sortedBy { it.date },
                knownDays = known.mapNotNull(::knownDay).sortedBy { it.date },
                hours = hours.values.sortedBy { it.start },
                sources = v["sources"].array.orEmpty().mapNotNull { s ->
                    s["name"].string?.let { Source(it, s["url"].string, s["license"].string) }
                },
            )
        }

        private fun ct(v: JsonElement?): Double? = v.number?.let { it / 10 }

        private fun band(v: JsonElement?): Band? =
            ct(v["p50"])?.let { Band(p10 = ct(v["p10"]) ?: it, p50 = it, p90 = ct(v["p90"]) ?: it) }

        private fun forecastDay(d: JsonElement): Day? {
            val key = d["date"].string ?: return null
            val price = d["price_eur_mwh"]
            val rating = d["classification"]
            val residual = d["residual_load_gw"]
            return Day(
                key = key,
                date = MarketTime.day(key) ?: return null,
                leadDays = d["lead_days"].number?.toInt(),
                band = band(price) ?: return null,
                minHourCt = ct(price["min_hour_p50"]),
                maxHourCt = ct(price["max_hour_p50"]),
                priceClass = PriceClass.from(rating["class"].string),
                p20Ct = ct(rating["p20"]),
                p80Ct = ct(rating["p80"]),
                windGw = d["wind_gw_mean"].number,
                solarGw = d["solar_gw_mean"].number,
                residualMinGw = residual["min"].number,
                residualMeanGw = residual["mean"].number,
                residualMaxGw = residual["max"].number,
                backtestMaeCt = ct(d["backtest_mae_eur_mwh"]),
            )
        }

        private fun knownDay(d: JsonElement): KnownDay? {
            val key = d["date"].string ?: return null
            val price = d["price_eur_mwh"]
            val earlier = d["earlier_forecast"]
            return KnownDay(
                key = key,
                date = MarketTime.day(key) ?: return null,
                meanCt = ct(price["mean"]) ?: return null,
                minCt = ct(price["min"]),
                maxCt = ct(price["max"]),
                earlierP50Ct = ct(earlier["price_eur_mwh"]["p50"]),
                earlierClass = PriceClass.from(earlier["classification"]["class"].string),
                earlierLeadDays = earlier["lead_days"].number?.toInt(),
            )
        }

        private fun knownHours(d: JsonElement): List<Hour> {
            val earlier = HashMap<Instant, Double>()
            for (row in d["earlier_forecast"]["hours"].array.orEmpty()) {
                val at = parseIsoInstant(row["ts"].string) ?: continue
                earlier[at] = ct(row["p50"]) ?: continue
            }
            return d["hours"].array.orEmpty().mapNotNull { row ->
                val at = parseIsoInstant(row["ts"].string) ?: return@mapNotNull null
                val price = ct(row["price_eur_mwh"]) ?: return@mapNotNull null
                Hour(at, knownCt = price, earlierP50Ct = earlier[at])
            }
        }

        private fun forecastHour(at: Instant, row: JsonElement) = Hour(
            start = at,
            band = band(row["price_eur_mwh"]),
            residualGw = row["residual_load_gw"].number,
            windGw = row["wind_gw"].number,
            solarGw = row["solar_gw"].number,
            loadGw = row["load_gw"].number,
        )
    }
}
