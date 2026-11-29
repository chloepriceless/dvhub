// DemoMarket.kt: öffentliche Daten für die Demo. Day-Ahead-Preise, Preisprognose und
// Beispielmeldungen in der Form von dvhub.online (siehe Market.kt und News.kt). Die App liest
// sie wie die echten Antworten, aber nichts davon kommt aus dem Netz. Wie DemoMarket.swift.
//
// Es sind dieselben Preise, mit denen die Demo-Anlage rechnet (DemoWorld): Was der Markt zeigt,
// passt zu Fahrplan, Historie und Leitstand.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.NewsItem
import capital.bikinibottom.dvhub.plant.PriceClass
import capital.bikinibottom.dvhub.plant.epochSeconds
import capital.bikinibottom.dvhub.plant.isoSeconds
import capital.bikinibottom.dvhub.plant.localDate
import capital.bikinibottom.dvhub.plant.rounded
import capital.bikinibottom.dvhub.plant.startIn
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import java.time.LocalDate
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max

class DemoMarket(val world: DemoWorld) {
    /** Antwort auf einen Abruf bei dvhub.online. null: Diesen Dienst kennt die Demo nicht. */
    fun respond(path: String, query: Map<String, String> = emptyMap(), now: Instant): JsonElement? =
        when (path.trim('/')) {
            "api/prices" -> {
                val today = MarketTime.startOfDay(now)
                prices(
                    from = parseIsoInstant(query["start"]) ?: today,
                    to = parseIsoInstant(query["end"]) ?: MarketTime.dayEnd(MarketTime.dayEnd(today)),
                )
            }
            "api/prices/tomorrow-status" -> jsonOf("status" to "available")
            "v1/residual-load/outlook" -> outlook(now)
            "api/news" -> news(query["limit"]?.toIntOrNull() ?: 30, query["offset"]?.toIntOrNull() ?: 0, now)
            else -> null
        }

    private fun eurMwh(ct: Double): JsonElement = json(rounded(ct * 100) / 10)

    // ── Day-Ahead-Preise ────────────────────────────────────────────────────

    /** Viertelstunden von `from` bis vor `to` (höchstens zehn Tage). */
    fun prices(from: Instant, to: Instant): JsonObject {
        val last = minOf(to, from.plusSeconds(10 * 86_400L))
        val rows = generateSequence(Instant.ofEpochSecond(ceil(from.epochSeconds / 900).toLong() * 900)) { it.plusSeconds(900) }
            .takeWhile { it < last }
            .map { jsonOf("ts" to isoSeconds(it), "price" to eurMwh(world.spotCt(it)), "resolution" to "15min") }
            .toList()
        return jsonOf("data" to rows, "bzn" to "DE-LU", "demo" to true)
    }

    // ── Preisprognose der nächsten Tage ─────────────────────────────────────

    /** Börsentag (deutsche Zeit) in Stundenmitteln (ct/kWh). */
    private inner class MarketDayStats(val date: LocalDate) {
        val hours: List<Pair<Instant, Double>> =
            generateSequence(date.startIn(MarketTime.zone)) { it.plusSeconds(3600) }
                .takeWhile { it < date.plusDays(1).startIn(MarketTime.zone) }
                .map { hour -> hour to (0L..3L).sumOf { world.spotCt(hour.plusSeconds(it * 900)) } / 4 }
                .toList()
        val mean = hours.sumOf { it.second } / hours.size
        val low = hours.minOf { it.second }
        val high = hours.maxOf { it.second }

        /** Der Tag der Demo-Welt, in dem der Mittag dieses Börsentags liegt. */
        val day: DemoWorld.Day = world.dayContaining(date.startIn(MarketTime.zone).plusSeconds(43_200))

        /** Abweichung einer Prognose `lead` Tage im Voraus vom späteren Börsenpreis (fest je Tag). */
        fun bias(lead: Int): Double = 1 + (DemoWorld.unit(day.number, 21) - 0.5) * 0.045 * lead
    }

    private fun quantile(sorted: List<Double>, q: Double): Double {
        val pos = q * (sorted.size - 1)
        val i = pos.toInt()
        return if (i + 1 < sorted.size) sorted[i] + (sorted[i + 1] - sorted[i]) * (pos - i) else sorted.last()
    }

    fun outlook(now: Instant): JsonObject {
        val today = now.localDate(MarketTime.zone)
        fun stats(offset: Int) = MarketDayStats(today.plusDays(offset.toLong()))

        // Üblicher Bereich: 20-%- und 80-%-Quantil der Tagesmittel der letzten vier Wochen.
        val recent = (1..28).map { stats(-it).mean }.sorted()
        val p20 = quantile(recent, 0.2)
        val p80 = quantile(recent, 0.8)
        fun rating(mean: Double) =
            (if (mean < p20) PriceClass.CHEAP else if (mean > p80) PriceClass.EXPENSIVE else PriceClass.NORMAL).id

        val known = listOf(0, 1).map { knownDay(stats(it), ::rating) }
        val forecast = FORECAST_DAYS.map { it to stats(it) }
        val days = forecast.map { (lead, s) ->
            val mean = s.mean * s.bias(lead)
            val band = 0.6 + 0.3 * lead
            val grid = GridForecast(s.day)
            jsonOf(
                "date" to s.date.toString(), "lead_days" to lead,
                "price_eur_mwh" to jsonOf(
                    "p10" to eurMwh(mean - band), "p50" to eurMwh(mean), "p90" to eurMwh(mean + band),
                    "min_hour_p50" to eurMwh(s.low * s.bias(lead)), "max_hour_p50" to eurMwh(s.high * s.bias(lead)),
                ),
                "classification" to jsonOf("class" to rating(mean), "p20" to eurMwh(p20), "p80" to eurMwh(p80)),
                "wind_gw_mean" to num(grid.wind, 1), "solar_gw_mean" to num(grid.solar * 0.3, 1),
                "residual_load_gw" to jsonOf(
                    "min" to num(grid.residual - 9, 1), "mean" to num(grid.residual, 1), "max" to num(grid.residual + 11, 1),
                ),
                "backtest_mae_eur_mwh" to num(9 + 2.5 * lead, 1),
            )
        }
        val issued = issuedAt(now)
        return jsonOf(
            "issued_at" to isoSeconds(issued), "weather_run_utc" to isoSeconds(issued.minusSeconds(5400)),
            "stale" to false, "model_version" to "demo", "days" to days, "known_days" to known,
            "hours" to forecast.flatMap { (lead, s) -> forecastHours(s, lead) }, "sources" to emptyList<Any>(),
        )
    }

    /** Wind, Sonne und Last im Netz (GW), passend zum Preisniveau des Tages. */
    private class GridForecast(day: DemoWorld.Day) {
        val wind = max(3.0, 34 - 32 * (day.priceLevel - 0.62) / 0.98)
        val solar = day.weather * (6 + 26 * day.season)
        val load = if (day.isWeekend) 46.0 else 55.0
        val residual = load - wind - solar * 0.35
    }

    private fun knownDay(s: MarketDayStats, rating: (Double) -> String): JsonObject {
        val earlier = s.bias(2)
        return jsonOf(
            "date" to s.date.toString(),
            "price_eur_mwh" to jsonOf("mean" to eurMwh(s.mean), "min" to eurMwh(s.low), "max" to eurMwh(s.high)),
            "hours" to s.hours.map { (at, ct) -> jsonOf("ts" to isoSeconds(at), "price_eur_mwh" to eurMwh(ct)) },
            "earlier_forecast" to jsonOf(
                "lead_days" to 2, "price_eur_mwh" to jsonOf("p50" to eurMwh(s.mean * earlier)),
                "classification" to jsonOf("class" to rating(s.mean * earlier)),
                "hours" to s.hours.map { (at, ct) -> jsonOf("ts" to isoSeconds(at), "p50" to eurMwh(ct * earlier)) },
            ),
        )
    }

    /** Prognose des Börsenpreises für eine Stunde (ct/kWh). */
    internal class HourForecast(val at: Instant, val lead: Int, val p10: Double, val p50: Double, val p90: Double)

    private fun hourForecasts(s: MarketDayStats, lead: Int): List<HourForecast> = s.hours.map { (at, ct) ->
        val p50 = ct * s.bias(lead)
        val spread = 0.8 + 0.4 * lead + 0.06 * abs(p50)
        HourForecast(at, lead, p50 - spread, p50, p50 + spread)
    }

    /** Alle Prognosestunden, dieselben wie in `outlook`. */
    internal fun hourForecasts(now: Instant): List<HourForecast> {
        val today = now.localDate(MarketTime.zone)
        return FORECAST_DAYS.flatMap { lead -> hourForecasts(MarketDayStats(today.plusDays(lead.toLong())), lead) }
    }

    /** Die Prognose kommt alle drei Stunden neu. */
    internal fun issuedAt(now: Instant): Instant =
        Instant.ofEpochSecond(Math.floorDiv(now.epochSecond, 10_800L) * 10_800)

    private fun forecastHours(s: MarketDayStats, lead: Int): List<JsonObject> {
        val grid = GridForecast(s.day)
        return hourForecasts(s, lead).mapIndexed { i, hour ->
            val sun = DemoWorld.bump(i.toDouble(), 12.5, 2.6) * grid.solar
            jsonOf(
                "ts" to isoSeconds(hour.at),
                "price_eur_mwh" to jsonOf(
                    "p10" to eurMwh(hour.p10), "p50" to eurMwh(hour.p50), "p90" to eurMwh(hour.p90),
                ),
                "residual_load_gw" to num(grid.load - grid.wind - sun, 1), "wind_gw" to num(grid.wind, 1),
                "solar_gw" to num(sun, 1), "load_gw" to num(grid.load, 1),
            )
        }
    }

    // ── Beispielmeldungen ───────────────────────────────────────────────────

    private class Sample(
        val source: String,
        /** Systemsymbol als Bild der Meldung (iOS-Name). */
        val symbol: String,
        /** Uhrzeit der Meldung (Stunden seit Mitternacht) und wie viele Tage sie zurückliegt. */
        val hour: Double,
        val daysAgo: Int,
        val title: String,
        val excerpt: String,
    )

    /**
     * Die Meldungen sind als Beispiele gekennzeichnet (Quelle) und erklären, was es in der Demo
     * zu sehen gibt. Keine echte Redaktion wird nachgeahmt.
     */
    private fun samples(): List<Sample> {
        val market = tr("Beispiel · Markt")
        val practice = tr("Beispiel · Praxis")
        val tech = tr("Beispiel · Technik")
        return listOf(
            Sample(
                market, "sun.max.trianglebadge.exclamationmark.fill", hour = 7.2, daysAgo = 0,
                tr("Sonniger Mittag drückt den Börsenpreis ins Minus"),
                tr("An sonnigen Tagen fällt der Day-Ahead-Preis um die Mittagszeit unter null. Die Demo-Anlage lädt dann den Akku und setzt die Einspeisung aus – zu sehen im Markt und im Leitstand."),
            ),
            Sample(
                practice, "battery.100percent.bolt", hour = 11.75, daysAgo = 0,
                tr("Abendspitze: Wann sich Einspeisen aus dem Akku lohnt"),
                tr("Am frühen Abend ist Strom an der Börse am teuersten. Der Fahrplan zeigt, wie viel Akku dafür frei ist – und was für die Nacht bleiben muss."),
            ),
            Sample(
                tech, "exclamationmark.octagon.fill", hour = 16.3, daysAgo = 1,
                tr("Not-Halt in zwei Schritten: So bleibt die Anlage in der Hand"),
                tr("Unter Mehr → Steuern hält DVhub alle eigenen Vorgaben an. In der Demo lässt sich das gefahrlos ausprobieren: Geschaltet wird nichts."),
            ),
            Sample(
                practice, "bolt.car.fill", hour = 9.4, daysAgo = 1,
                tr("E-Auto: Mindest-Ladestand zur Abfahrt, der Rest wenn es günstig ist"),
                tr("Mit Wochenplan und Einmal-Ziel plant DVhub das Laden um Preise und Sonne herum. „Sofort laden“ geht jederzeit und ist im Energiefluss sofort zu sehen."),
            ),
            Sample(
                market, "wind", hour = 18.1, daysAgo = 2,
                tr("Residuallast: Was die Ampel der nächsten Tage sagt"),
                tr("Wenig Wind und wenig Sonne machen Strom teuer. Die Tageskarten im Markt zeigen, wo das Tagesmittel im üblichen Bereich der letzten vier Wochen liegt."),
            ),
            Sample(
                tech, "square.grid.2x2.fill", hour = 8.0, daysAgo = 2,
                tr("Widgets und Sperrbildschirm: Akkustand auf einen Blick"),
                tr("Akku, Erzeugung, Netz und Tagesergebnis stehen als Widget bereit – in der Demo mit den Werten der Beispielanlage."),
            ),
            Sample(
                practice, "chart.bar.xaxis", hour = 14.5, daysAgo = 4,
                tr("Historie lesen: Autarkie, Eigenverbrauch und das Ergebnis des Tages"),
                tr("Tag, Woche, Monat und Jahr zeigen, woher der Strom kam, wohin der Solarstrom ging und was die Anlage verdient oder gekostet hat."),
            ),
            Sample(
                market, "arrow.up.arrow.down", hour = 10.2, daysAgo = 5,
                tr("Dynamischer Tarif: Einspeisung und Bezug in einem Bild"),
                tr("Balken zeigen, was die Einspeisung bringt, die Linie, was der Bezug kostet. Der Abstand ist die Spanne, mit der ein Akku arbeiten kann."),
            ),
        )
    }

    fun news(limit: Int, offset: Int, now: Instant): JsonObject {
        val today = world.dayContaining(now)
        val all = samples().mapIndexed { i, s ->
            // Jede Meldung kommt täglich zur selben Uhrzeit: heute, sobald es so spät ist, sonst
            // gestern. `daysAgo` geht davon noch ab.
            val dueToday = today.atHour(s.hour) <= now
            val at = world.dayAfter(today, -s.daysAgo - (if (dueToday) 0 else 1)).atHour(s.hour)
            at to jsonOf(
                "title" to s.title, "excerpt" to s.excerpt, "link" to "$NEWS_URL?beispiel=${i + 1}",
                "source_name" to s.source, "published_at" to isoSeconds(at), "image" to NewsItem.SYMBOL_PREFIX + s.symbol,
            )
        }.sortedByDescending { it.first }.map { it.second }
        val skip = max(0, offset)
        return jsonOf(
            "items" to all.drop(skip).take(max(0, limit)), "total" to all.size, "offset" to skip,
            "available" to true, "demo" to true,
        )
    }

    companion object {
        /** Vorlauf der Prognosetage. Davor stehen die Börsenpreise schon fest. */
        private val FORECAST_DAYS = 2..8

        /** Wo „mehr“ zu lesen ist: die öffentliche Nachrichtenseite. */
        const val NEWS_URL = "https://dvhub.online/nachrichten"
    }
}
