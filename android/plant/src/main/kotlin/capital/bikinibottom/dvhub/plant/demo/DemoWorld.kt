// DemoWorld.kt: die Welt der Demo-Anlage. Sonne, Wetter, Verbrauch und Börsenpreise sind reine
// Funktionen der Zeit. Wie DemoWorld.swift.
//
// Nichts hier kommt aus dem Netz, und nichts ist Zufall: Derselbe Zeitpunkt ergibt immer
// dieselben Werte, in der App, im Widget und im Test. So passt der Leitstand zur Historie und
// der Markt zum Fahrplan, und ein Tag sieht morgen noch so aus wie heute.
//
// Die Anlage lebt in der Zeitzone des Geräts: Ihre Sonne steht, wie die Uhr des Handys es
// erwarten lässt. Die Börsenpreise folgen derselben Uhr.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.plant.localDate
import capital.bikinibottom.dvhub.plant.rounded
import capital.bikinibottom.dvhub.plant.secondsBetween
import capital.bikinibottom.dvhub.plant.startIn
import capital.bikinibottom.dvhub.plant.twoDigits
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlin.math.PI
import kotlin.math.cos
import kotlin.math.exp
import kotlin.math.floor
import kotlin.math.max
import kotlin.math.pow
import kotlin.math.sin

/**
 * `zone` ist die Zeitzone der Anlage (die des Geräts), `startedAt` der Beginn der Demo.
 * Ab zwei Tagen davor ist das Wetter freundlich: Wer die Demo ansieht, soll die Anlage arbeiten
 * sehen, und der Akku soll nicht von einer grauen Woche leer sein. Die Tage davor (Historie)
 * tragen das übliche Wetter der Jahreszeit.
 */
class DemoWorld(val zone: ZoneId, startedAt: Instant? = null) {
    private val brightFrom: LocalDate? = startedAt?.minusSeconds(2 * 86_400L)?.localDate(zone)

    /**
     * Nummer des Tages, an dem die Kette der Tagesläufe beginnt: 1. Januar, zwei Jahre vor dem
     * Start. Von dort an beginnt jeder Tag mit dem Ladestand, mit dem der Vortag endete
     * (DemoPlant.startSoc).
     */
    internal val origin: Int = LocalDate.of((startedAt?.localDate(zone)?.year ?: 2026) - 2, 1, 1).toEpochDay().toInt()

    // ── Tag ─────────────────────────────────────────────────────────────────

    data class Day(
        val date: LocalDate,
        val zone: ZoneId,
        val start: Instant,
        val end: Instant,
        /** 0 = tiefster Winter … 1 = Hochsommer. */
        val season: Double,
        /** Anteil der Leistung eines wolkenlosen Tages (0 … 1). */
        val weather: Double,
        /** Preisniveau an der Börse (Wind, Nachfrage), um 1. */
        val priceLevel: Double,
        /** Sonnenaufgang, Tageslänge und höchster Sonnenstand in Stunden seit Mitternacht. */
        val sunrise: Double,
        val dayLength: Double,
        val noon: Double,
        /** Leistung bei wolkenlosem Himmel am Mittag (kW). */
        val clearPeakKw: Double,
    ) {
        /** Fortlaufende Nummer des Tages. */
        val number: Int get() = date.toEpochDay().toInt()

        /** 1 = Montag … 7 = Sonntag. */
        val weekday: Int get() = date.dayOfWeek.value
        val isWeekend: Boolean get() = weekday >= 6
        val isWorkday: Boolean get() = weekday <= 5

        /** Sonnig genug, um das Auto mittags aus der Sonne zu laden. */
        val isSunny: Boolean get() = weather >= 0.6

        /** Viertelstunden des Tages (96, bei Zeitumstellung 92 oder 100). */
        val slotCount: Int get() = max(1, rounded(secondsBetween(start, end) / 900).toInt())

        fun slotStart(index: Int): Instant = start.plusSeconds(index * 900L)

        /**
         * Uhrzeit als Stunden seit Mitternacht, nach der Uhr an der Wand. An Tagen mit
         * Zeitumstellung springt sie mit. Das Tagesende ist 24.
         */
        fun hourOf(at: Instant): Double =
            Duration.between(date.atStartOfDay(), at.atZone(zone).toLocalDateTime())
                .let { it.seconds + it.nano / 1e9 } / 3600

        /**
         * Zeitpunkt zu einer Uhrzeit dieses Tages (Stunden seit Mitternacht). Eine Uhrzeit, die
         * es zweimal gibt (Herbst), meint das erste Mal. Eine, die es nicht gibt (Frühjahr),
         * meint den ersten Augenblick danach.
         */
        fun atHour(hour: Double): Instant {
            val local = date.atStartOfDay().plusNanos(rounded(hour * 3600e9).toLong())
            val gap = zone.rules.getTransition(local)?.takeIf { it.isGap }
            return gap?.instant ?: local.atZone(zone).toInstant()
        }

        /** „HH:MM“ nach der Uhr der Anlage (Tagesende → 00:00). */
        fun clockOf(at: Instant): String {
            val minutes = rounded(hourOf(at) * 60).toInt()
            return "${twoDigits((minutes / 60) % 24)}:${twoDigits(minutes % 60)}"
        }
    }

    fun dayContaining(at: Instant): Day = dayOf(at.localDate(zone))

    fun dayAfter(day: Day, days: Int = 1): Day = dayOf(day.date.plusDays(days.toLong()))

    fun dayOf(date: LocalDate): Day {
        val number = date.toEpochDay().toInt()
        val start = date.startIn(zone)
        val season = (cos(2 * PI * (date.dayOfYear - 172.0) / 365.25) + 1) / 2

        // Im Winter meist grau mit einzelnen klaren Tagen, im Sommer meist freundlich.
        val low = 0.08 + 0.17 * season
        val usual = low + (1 - low) * unit(number, 1).pow(2.2 - 1.3 * season)
        val bright = brightFrom != null && date >= brightFrom
        val weather = if (bright) max(usual, 0.74 + 0.24 * unit(number, 2)) else usual

        // Mehrtägige Wellen (Wind) und Tagesrauschen. Im Winter höher, am Wochenende niedriger.
        val wave = 1.04 + 0.26 * sin(2 * PI * number / 8.7 + 1.3) + 0.22 * (unit(number, 3) - 0.5) + 0.10 * (1 - season)
        val level = if (date.dayOfWeek.value >= 6) wave * 0.9 else wave

        val dayLength = 7.9 + 8.5 * season
        val summerHours = zone.rules.getDaylightSavings(start.plusSeconds(43_200)).seconds / 3600.0
        val noon = 12.35 + summerHours
        return Day(
            date = date,
            zone = zone,
            start = start,
            end = date.plusDays(1).startIn(zone),
            season = season,
            weather = weather,
            priceLevel = level.coerceIn(0.62, 1.6),
            sunrise = noon - dayLength / 2,
            dayLength = dayLength,
            noon = noon,
            clearPeakKw = DemoPlant.KWP * (0.40 + 0.36 * season),
        )
    }

    /** „HH:MM“ eines Zeitpunkts nach der Uhr der Anlage. */
    internal fun clock(at: Instant): String = dayContaining(at).clockOf(at)

    /** Minuten seit Mitternacht nach der Uhr der Anlage. */
    internal fun minuteOfDay(at: Instant): Int = at.atZone(zone).toLocalTime().toSecondOfDay() / 60

    // ── Erzeugung und Verbrauch (kW) ────────────────────────────────────────

    /** Leistung der Photovoltaik zur Stunde `hour` des Tages. */
    fun pvKw(day: Day, hour: Double): Double {
        val x = (hour - day.sunrise) / day.dayLength
        if (x <= 0 || x >= 1) return 0.0
        val shape = sin(PI * x).pow(1.25)
        // Wolken: träge Schwankung, bei grauem Himmel stärker.
        val p1 = unit(day.number, 5) * 2 * PI
        val p2 = unit(day.number, 6) * 2 * PI
        val clouds = 1 + (0.10 * sin(hour * 3.1 + p1) + 0.05 * sin(hour * 11.3 + p2)) * (1.25 - day.weather)
        return max(0.0, day.clearPeakKw * shape * day.weather * clouds)
    }

    /** Verbrauch des Hauses ohne E-Auto: Grundlast, Morgen und Abend, Wärmepumpe, Geräte. */
    fun houseKw(day: Day, hour: Double): Double {
        var kw = 0.26
        kw += if (day.isWeekend) {
            0.45 * bump(hour, 8.8, 1.1) + 0.45 * bump(hour, 12.8, 1.1) + 0.80 * bump(hour, 19.0, 1.8)
        } else {
            0.50 * bump(hour, 7.1, 0.9) + 0.30 * bump(hour, 12.7, 1.0) + 0.85 * bump(hour, 19.3, 1.7)
        }
        kw += heatPumpKw(day, hour)
        // Kochen
        if (hour >= 18.25 && hour < 18.75) kw += 1.7
        if (day.isWeekend && hour >= 12.25 && hour < 12.75) kw += 1.5
        // Spülmaschine: mittags oder abends
        val dish = if (unit(day.number, 7) < 0.5) 13.25 else 20.5
        if (hour >= dish && hour < dish + 0.5) kw += 1.9 else if (hour >= dish + 0.5 && hour < dish + 1.25) kw += 0.35
        // Waschmaschine: an knapp jedem zweiten Tag
        if (unit(day.number, 8) < 0.45) {
            if (hour >= 10.5 && hour < 11.0) kw += 2.0 else if (hour >= 11.0 && hour < 12.0) kw += 0.25
        }
        return kw
    }

    /** Warmwasser-Wärmepumpe: im Winter öfter (in Takten), im Sommer mittags aus der Sonne. */
    fun heatPumpKw(day: Day, hour: Double): Double {
        val winter = 1 - day.season
        val phase = unit(day.number, 4) * 2 * PI
        var kw = winter * 0.32 * (0.55 + 0.45 * sin(2 * PI * hour / 2.4 + phase)) * (if (hour < 6) 0.8 else 1.0)
        if (hour >= 12.5 && hour < 13.5) kw += 0.5 * day.season
        return max(0.0, kw)
    }

    // ── E-Auto ──────────────────────────────────────────────────────────────

    /**
     * Ladeleistung, die der Plan für das Auto vorsieht (kW): an sonnigen Werktagen mittags aus
     * der Sonne, sonst in der Nacht darauf zum günstigen Preis.
     */
    fun evPlanKw(day: Day, hour: Double, previous: Day): Double = when {
        day.isWorkday && day.isSunny && hour >= NOON_START && hour < NOON_START + NOON_HOURS -> NOON_KW
        previous.isWorkday && !previous.isSunny && hour >= NIGHT_START && hour < NIGHT_START + NIGHT_HOURS -> NIGHT_KW
        else -> 0.0
    }

    /** Das Auto ist unterwegs (nicht angesteckt). */
    fun evAway(day: Day, hour: Double): Boolean = day.isWorkday && hour >= EV_AWAY_FROM && hour < EV_AWAY_UNTIL

    /** Ladestand des Autos nach Plan, bezogen auf das Ziel `target` (%). */
    fun evSocPct(day: Day, hour: Double, previous: Day, target: Double): Double {
        val trip = EV_TRIP_PCT
        val empty = target - trip
        if (!day.isWorkday || hour < EV_AWAY_FROM) {
            // Nach einem grauen Werktag wird seine Fahrt erst in dieser Nacht nachgeladen.
            if (!previous.isWorkday || previous.isSunny) return target
            return when {
                hour < NIGHT_START -> empty
                hour < NIGHT_START + NIGHT_HOURS -> empty + trip * (hour - NIGHT_START) / NIGHT_HOURS
                else -> target
            }
        }
        return when {
            hour < EV_AWAY_UNTIL -> target - trip * (hour - EV_AWAY_FROM) / (EV_AWAY_UNTIL - EV_AWAY_FROM)
            !day.isSunny || hour < NOON_START -> empty
            hour < NOON_START + NOON_HOURS -> empty + trip * (hour - NOON_START) / NOON_HOURS
            else -> target
        }
    }

    // ── Börse und Tarif (ct/kWh) ────────────────────────────────────────────

    /** Day-Ahead-Preis der Viertelstunde, in der `hour` (Uhrzeit an der Wand) liegt. */
    fun spotCt(day: Day, hour: Double): Double {
        val slot = floor(hour * 4).toInt()
        val h = (slot + 0.5) / 4
        val base = if (day.isWeekend) {
            7.0 + 3.0 * bump(h, 9.0, 1.8) + 8.0 * bump(h, 18.8, 1.8)
        } else {
            7.2 + 5.5 * bump(h, 7.6, 1.5) + 9.5 * bump(h, 18.6, 1.7) + 1.2 * bump(h, 21.5, 2.0)
        }
        // Solarstrom drückt den Preis um die Mittagszeit, an sonnigen Tagen bis unter null und
        // an jedem zweiten Tag (viel Wind dazu) deutlich tiefer.
        val depth = day.weather.pow(1.2) * (10.5 + 1.5 * day.season) *
            (if (day.number % 2 == 0) 1.25 else 0.8) * (if (day.isWeekend) 1.15 else 1.0)
        val dip = depth * bump(h, day.noon + 0.6, 0.9 + day.dayLength * 0.05)
        val jitter = (unit(day.number * 131 + slot, 9) - 0.5) * 0.7
        return rounded(max(-13.0, day.priceLevel * base - dip + jitter) * 100) / 100
    }

    fun spotCt(at: Instant): Double = dayContaining(at).let { spotCt(it, it.hourOf(at)) }

    companion object {
        /** Fahrt an Werktagen von 07:00 bis 08:30. Sie kostet diesen Anteil des Auto-Akkus. */
        const val EV_TRIP_PCT = 7.0
        const val EV_BATTERY_KWH = 60.0
        const val EV_AWAY_FROM = 7.0
        const val EV_AWAY_UNTIL = 8.5
        private const val NOON_START = 11.5
        private const val NOON_KW = 4.2
        private const val NOON_HOURS = 1.0
        private const val NIGHT_START = 2.0
        private const val NIGHT_KW = 8.4
        private const val NIGHT_HOURS = 0.5

        /** Aufschläge des dynamischen Tarifs der Demo-Anlage. */
        const val MARKUP_CT = 1.5
        const val GRID_CHARGES_CT = 9.1
        const val LEVIES_CT = 4.2
        const val VAT_PCT = 19.0

        /** Eigener Bezugspreis brutto: Börse, Aufschlag, Netzentgelt, Umlagen und Mehrwertsteuer. */
        fun importCt(spot: Double): Double =
            rounded((spot + MARKUP_CT + GRID_CHARGES_CT + LEVIES_CT) * (1 + VAT_PCT / 100) * 100) / 100

        /** Gleichverteilte Zahl in 0 ..< 1, fest für `n` und `salt` (SplitMix64 wie in Swift). */
        internal fun unit(n: Int, salt: Int): Double {
            var z = n.toLong().toULong() * 0x9E3779B97F4A7C15uL + salt.toULong() * 0xD1B54A32D192ED03uL
            z = (z xor (z shr 30)) * 0xBF58476D1CE4E5B9uL
            z = (z xor (z shr 27)) * 0x94D049BB133111EBuL
            z = z xor (z shr 31)
            return (z shr 11).toLong() / 9_007_199_254_740_992.0
        }

        internal fun bump(h: Double, mu: Double, sigma: Double): Double {
            val d = (h - mu) / sigma
            return exp(-d * d / 2)
        }
    }
}
