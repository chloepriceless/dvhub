// Die Demo rechnet wie auf dem iPhone: Aufgezeichnete Antworten der Swift-Beispielanlage werden
// hier Schritt für Schritt wiederholt (Live-Werte, Antworten, Bedienen).
//
// `demo-ios.json` stammt aus ios/DVhubLink (Stand dc4bc4b1). `min` sind Minuten seit dem Start
// der Demo, dazu kommen je sieben Sekunden.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.decodeJson
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.ZoneId
import kotlin.math.abs
import kotlin.math.floor

class DemoParityTest {
    @Test
    fun sameAnswersAsOnTheIPhone() {
        val text = javaClass.getResource("/demo-ios.json")!!.readText()
        val differences = ArrayList<String>()
        var steps = 0
        for (session in decodeJson(text).array!!) {
            val start = parseIsoInstant(session["startedAt"].string)!!
            val plant = DemoPlant(DemoState(start), ZoneId.of(session["zone"].string))
            val market = DemoMarket(plant.world)
            for (step in session["steps"].array!!) {
                steps += 1
                val now = start.plusSeconds(step["min"].long!! * 60 + 7)
                val method = step["method"].string!!
                val path = step["path"].string!!
                val where = "${session["name"].string}, ${step["min"].long} min, $method $path"
                val actual = when (method) {
                    "LIVE" -> plant.compactStatus(now)
                    "MARKET" -> market.respond(path, now = now)
                    else -> plant.respond(method, path, step["body"], now).let {
                        assertEquals(where, step["status"].long, it.status.toLong())
                        it.body
                    }
                }
                compare(where, step["response"], actual, differences)
            }
        }
        assertTrue("Schritte: $steps", steps > 100)
        assertEquals("${differences.size} Abweichungen", "", differences.take(40).joinToString("\n"))
    }

    private fun compare(where: String, expected: JsonElement?, actual: JsonElement?, out: MutableList<String>) {
        val a = expected.double
        val b = actual.double
        when {
            expected is JsonObject && actual is JsonObject ->
                // Zusätzliche Felder sind erlaubt: Android liefert z. B. auch `range.start` und `range.end`.
                // Den Ladeplan leitet Android aus dem Fahrplan ab. Seine Summen folgen deshalb nicht Swift.
                for (key in expected.keys - PLAN_SUMS) compare("$where.$key", expected[key], actual[key], out)
            expected is JsonArray && actual is JsonArray && expected.size == actual.size ->
                expected.indices.forEach { compare("$where[$it]", expected[it], actual[it], out) }
            a != null && b != null -> if (!sameValue(a, b)) out += "$where: $a ≠ $b"
            expected != actual -> out += "$where: $expected ≠ $actual"
        }
    }

    /**
     * Sinus und Exponentialfunktion dürfen je nach Rechner in der letzten Stelle abweichen. Das
     * kann eine gerundete Zahl um eine Stelle verschieben. Zeitstempel müssen genau stimmen.
     */
    private fun sameValue(a: Double, b: Double): Boolean {
        val whole = a == floor(a) && b == floor(b)
        val step = if (!whole) 0.011 else if (abs(a) < 1e6) 1.0 else 0.0
        return abs(a - b) <= step
    }

    private companion object {
        val PLAN_SUMS = setOf("energyKwh", "socAtDeparture")
    }
}
