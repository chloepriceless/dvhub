// Support.kt: kleine Helfer für Zahlen, Zeit und JSON-Vergleich.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import java.math.BigDecimal
import java.time.DateTimeException
import java.time.Duration
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.temporal.ChronoUnit
import kotlin.math.abs
import kotlin.math.truncate
import kotlin.math.withSign

// ── Zahlen ──────────────────────────────────────────────────────────────────

private val decimal = Regex("""[+-]?([0-9]+(\.[0-9]*)?|\.[0-9]+)([eE][+-]?[0-9]+)?""")

/** Zahl oder Zahl als Text („12,5“). Alles andere und nicht Endliches wird null, nie 0. */
internal val JsonElement?.number: Double?
    get() = double
        ?: string?.trim()?.replace(',', '.')?.takeIf { decimal.matches(it) }?.toDouble()?.takeIf { it.isFinite() }

/** Rundet bei ,5 weg von null wie Swift `rounded()`. `kotlin.math.round` rundet dort zur geraden Zahl. */
internal fun rounded(x: Double): Double {
    val whole = truncate(x)
    return if (abs(x - whole) >= 0.5) whole + 1.0.withSign(x) else whole
}

/** Summe der bekannten Werte; null, wenn keiner bekannt ist. */
internal fun sumKnown(vararg values: Double?): Double? = values.filterNotNull().takeIf { it.isNotEmpty() }?.sum()

internal fun twoDigits(n: Int): String = n.toString().padStart(2, '0')

// ── Zeit ────────────────────────────────────────────────────────────────────

internal fun secondsBetween(from: Instant, to: Instant): Double =
    Duration.between(from, to).let { it.seconds + it.nano / 1e9 }

internal fun Instant.plusSec(seconds: Double): Instant = plusNanos(rounded(seconds * 1e9).toLong())

internal val Instant.epochSeconds: Double get() = epochSecond + nano / 1e9

/** „2026-11-15T06:30:00Z“, ohne Sekundenbruchteile. */
internal fun isoSeconds(at: Instant): String = at.truncatedTo(ChronoUnit.SECONDS).toString()

internal fun Instant.localDate(zone: ZoneId): LocalDate = atZone(zone).toLocalDate()

/** Erster Augenblick des Tages (nicht immer 00:00: In manchen Zonen beginnt die Sommerzeit um Mitternacht). */
internal fun LocalDate.startIn(zone: ZoneId): Instant = atStartOfDay(zone).toInstant()

private val dateKey = Regex("""([0-9]{1,4})(?:-([0-9]{1,2})(?:-([0-9]{1,2}))?)?""")

/** „2026-11-13“, „2026-11“ (Monatserster) oder „2026“ (1. Januar). Unmögliche Daten werden null. */
internal fun parseDateKey(key: String): LocalDate? {
    val (year, month, day) = dateKey.matchEntire(key)?.destructured ?: return null
    return try {
        LocalDate.of(year.toInt(), month.ifEmpty { "1" }.toInt(), day.ifEmpty { "1" }.toInt())
    } catch (_: DateTimeException) {
        null
    }
}

/** Teilt eine nach Zeit geordnete Reihe an jeder Lücke. */
internal fun <T : Any> splitAtGaps(items: List<T>, start: (T) -> Instant, end: (T) -> Instant): List<List<T>> {
    val runs = ArrayList<ArrayList<T>>()
    for (item in items) {
        val run = runs.lastOrNull()
        if (run != null && abs(secondsBetween(end(run.last()), start(item))) < 1) run += item
        else runs += arrayListOf(item)
    }
    return runs
}

// ── JSON ────────────────────────────────────────────────────────────────────

/** Gleicher Inhalt. Zahlen zählen nach Wert: `1` und `1.0` sind gleich, auch tief verschachtelt. */
internal fun sameJson(a: JsonElement?, b: JsonElement?): Boolean = when {
    a is JsonObject && b is JsonObject -> a.keys == b.keys && a.entries.all { (k, v) -> sameJson(v, b.getValue(k)) }
    a is JsonArray && b is JsonArray -> a.size == b.size && a.indices.all { sameJson(a[it], b[it]) }
    a is JsonPrimitive && b is JsonPrimitive -> a == b || sameNumber(a, b)
    else -> a == b
}

private fun sameNumber(a: JsonPrimitive, b: JsonPrimitive): Boolean {
    fun value(p: JsonPrimitive): BigDecimal? = if (p.isString) null else p.content.toBigDecimalOrNull()
    val x = value(a) ?: return false
    val y = value(b) ?: return false
    return x.compareTo(y) == 0
}

/** Alle Felder bleiben in ihrer Reihenfolge, `changes` überschreibt oder ergänzt. */
internal fun JsonObject.changed(vararg changes: Pair<String, JsonElement>): JsonObject = JsonObject(this + changes)
