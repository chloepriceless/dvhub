package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.decodeJson
import capital.bikinibottom.dvhub.link.parseIsoInstant
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import java.time.Instant
import java.time.LocalDateTime
import java.time.ZoneId

val BERLIN: ZoneId = ZoneId.of("Europe/Berlin")

fun iso(text: String): Instant = parseIsoInstant(text) ?: throw AssertionError("Keine Zeit: $text")

fun ms(text: String): Long = iso(text).toEpochMilli()

fun parsed(text: String): JsonElement = decodeJson(text)

/** Zeitpunkt nach der Uhr an der Wand. */
fun local(y: Int, m: Int, d: Int, h: Int = 12, min: Int = 0, zone: ZoneId = BERLIN): Instant =
    LocalDateTime.of(y, m, d, h, min).atZone(zone).toInstant()

fun assertClose(expected: Double, actual: Double?, tolerance: Double = 1e-9, message: String = "") {
    assertNotNull("$message: erwartet $expected, aber kein Wert", actual)
    org.junit.Assert.assertEquals(message, expected, actual!!, tolerance)
}

fun assertIn(range: ClosedFloatingPointRange<Double>, value: Double?, message: String = "") =
    assertTrue("$message: $value liegt nicht in $range", value != null && value in range)

/** Gleicher Inhalt, Zahlen nach Wert. */
fun assertJson(expected: JsonElement?, actual: JsonElement?) {
    if (!sameJson(expected, actual)) fail("erwartet $expected\nbekommen $actual")
}

fun <P> EditResult<P>.body(): JsonObject = when (this) {
    is EditResult.Send -> body
    is EditResult.Refused -> throw AssertionError("abgelehnt: $problem")
}

fun <P> EditResult<P>.problem(): P? = (this as? EditResult.Refused)?.problem
