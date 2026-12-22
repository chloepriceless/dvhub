// Format.kt: Zahlen, Einheiten und Zeiten für App, Widgets und Kurzbefehle (wie Format.swift).
// Ein fehlender Wert ist immer „–“, nie 0.

package capital.bikinibottom.dvhub.shared

import capital.bikinibottom.dvhub.link.tr
import java.math.RoundingMode
import java.text.NumberFormat
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle
import java.util.Currency
import java.util.Locale
import kotlin.math.abs

object Format {
    /** Solange es nur deutsche Texte gibt, auch deutsche Zahlen und Daten. */
    val locale: Locale = Locale.GERMANY
    const val NONE = "–"
    private const val NBSP = ' '

    private fun ok(v: Double?): Double? = v?.takeIf { it.isFinite() }

    private fun decimal(v: Double, digits: Int): String =
        NumberFormat.getNumberInstance(locale).apply {
            minimumFractionDigits = digits
            maximumFractionDigits = digits
            roundingMode = RoundingMode.HALF_EVEN
        }.format(v).unsignedZero()

    private fun currency(v: Double): String =
        NumberFormat.getCurrencyInstance(locale).apply { currency = Currency.getInstance("EUR") }
            .format(v).unsignedZero()

    /** „-0,0“ wird „0,0“, sonst ein echtes Minuszeichen. */
    private fun String.unsignedZero(): String {
        val negative = startsWith('-') || startsWith('−')
        if (!negative) return this
        val rest = drop(1)
        return if (rest.none { it in '1'..'9' }) rest else "−$rest"
    }

    fun number(v: Double?, digits: Int = 1): String = ok(v)?.let { decimal(it, digits) } ?: NONE

    /** 850 W, 4,2 kW, ohne Vorzeichen. */
    fun power(w: Double?): String = ok(w)?.let {
        val a = abs(it)
        if (a >= 1000) "${decimal(a / 1000, 1)}${NBSP}kW" else "${decimal(a, 0)}${NBSP}W"
    } ?: NONE

    /** Mit Vorzeichen: −1,2 kW */
    fun signedPower(w: Double?): String = ok(w)?.let { (if (it <= -0.5) "−" else "") + power(it) } ?: NONE

    fun energy(kwh: Double?): String =
        ok(kwh)?.let { "${decimal(it, if (abs(it) >= 100) 0 else 1)}${NBSP}kWh" } ?: NONE

    fun percent(p: Double?): String = ok(p)?.let { "${decimal(it, 0)}${NBSP}%" } ?: NONE

    fun euro(e: Double?): String = ok(e)?.let(::currency) ?: NONE

    /** +3,21 €, −0,84 € */
    fun signedEuro(e: Double?): String = ok(e)?.let {
        if (abs(it) < 0.005) currency(0.0) else (if (it > 0) "+" else "") + currency(it)
    } ?: NONE

    fun ct(c: Double?): String = ok(c)?.let { "${decimal(it, 1)}${NBSP}ct" } ?: NONE

    /** Arbeitspreise auf den Hundertstel-Cent: 28,37 ct/kWh */
    fun ctPerKwh(c: Double?): String = ok(c)?.let { "${decimal(it, 2)}${NBSP}ct/kWh" } ?: NONE

    /** 30 Min., 2 Std. 15 Min. */
    fun hours(h: Double?): String = ok(h)?.let {
        val minutes = Math.round(it * 60)
        listOfNotNull(
            tr("%@ Std.", minutes / 60).takeIf { _ -> minutes >= 60 },
            tr("%@ Min.", minutes % 60).takeIf { _ -> minutes % 60 != 0L || minutes < 60 },
        ).joinToString(" ")
    } ?: NONE

    fun time(at: Instant, zone: ZoneId = ZoneId.systemDefault()): String =
        DateTimeFormatter.ofPattern("HH:mm", locale).format(at.atZone(zone))

    fun dateTime(at: Instant, now: Instant = Instant.now(), zone: ZoneId = ZoneId.systemDefault()): String {
        val local = at.atZone(zone)
        return if (local.toLocalDate() == now.atZone(zone).toLocalDate()) tr("heute %@", time(at, zone))
        else DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
            .withLocale(locale).format(local)
    }

    /** „Heute“, „Gestern“, „Morgen“, sonst Wochentag und Datum. */
    fun day(date: LocalDate, today: LocalDate): String = when (date) {
        today -> tr("Heute")
        today.minusDays(1) -> tr("Gestern")
        today.plusDays(1) -> tr("Morgen")
        else -> DateTimeFormatter.ofPattern("EE, d. MMM", locale).format(date)
    }
}
