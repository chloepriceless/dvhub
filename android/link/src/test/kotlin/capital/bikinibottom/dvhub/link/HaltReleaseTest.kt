// HaltReleaseTest.kt: Not-Halt mit Geräten, die noch nicht zurückgesetzt sind. Wie HaltReleaseTests.swift.

package capital.bikinibottom.dvhub.link

import kotlinx.serialization.json.JsonElement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HaltReleaseTest {
    private fun release(vararg fields: Pair<String, Any?>): HaltRelease? =
        LiveStatus.from(jsonOf("emergencyStop" to true, "emergencyStopRelease" to jsonOf(*fields)))!!.haltRelease

    /** Form wie `Releases::slice` in halt_retry.rs. */
    private fun device(label: String, kind: String, state: String, outcome: String? = null): JsonElement {
        val open = state == "retrying" || state == "failed"
        val more = if (open) arrayOf("attempts" to 2, "maxAttempts" to 5, "nextAttemptAt" to null, "error" to "timeout") else emptyArray()
        val result = if (outcome != null) arrayOf("outcome" to outcome) else emptyArray()
        return jsonOf("device" to "x", "label" to label, "kind" to kind, "state" to state, *more, *result)
    }

    @Test
    fun withoutOpenDevicesNothingIsClaimed() {
        assertNull("ältere Box ohne das Feld", LiveStatus.from(jsonOf("emergencyStop" to true))!!.haltRelease)
        assertNull(release("open" to false, "devices" to emptyList<Any>()))
        assertNull(release("open" to false, "devices" to listOf(device("Akku", "Akku", "released"))))
    }

    @Test
    fun devicesThatAreNotReset() {
        val r = release(
            "open" to true,
            "devices" to listOf(
                device("Akku", "Akku", "retrying", "notDelivered"), device("Wallbox", "Wallbox", "failed"),
                device("Heizstab", "Heizstab", "released"),
            ),
        )!!
        assertEquals(
            listOf("nicht zurückgesetzt, Befehl kam nicht an · Versuch 2 von 5", "nicht zurückgesetzt · aufgegeben", "zurückgesetzt"),
            r.devices.map { it.text },
        )
        assertEquals("Akku und Wallbox nicht zurückgesetzt, bitte am Gerät abschalten", r.headline)
        assertTrue(r.advice.contains("kann dort noch wirken"))
        assertTrue(r.advice.endsWith("DVhub versucht es weiter, nur mit dem Abschaltbefehl."))
    }

    @Test
    fun unprovenIsNotTheSameAsNotReset() {
        val r = release("open" to true, "devices" to listOf(device("Akku (LG)", "Akku", "failed", "unknown")))!!
        assertEquals("Akku: nicht feststellbar, ob zurückgesetzt, bitte am Gerät prüfen", r.headline)
        assertFalse(r.advice.contains("kann dort noch wirken"))
        assertTrue(r.advice.contains("Not-Halt noch einmal auslösen"))
        val sma = release("open" to true, "devices" to listOf(device("Akku", "Akku", "failed", "accepted")))!!
        assertEquals("Abschaltbefehl angenommen, vom Gerät nicht bestätigt", sma.devices.first().text)
    }

    @Test
    fun firstPassAndUnreadableAnswers() {
        val p = release("open" to false, "pending" to true, "devices" to listOf(device("Akku", "Akku", "running")))!!
        assertEquals("DVhub setzt die Geräte gerade zurück", p.headline)
        assertTrue(p.open.isEmpty())
        // Offen gemeldet, aber nichts Lesbares dabei: nie „alles zurückgesetzt“.
        assertEquals(1, release("open" to true, "devices" to "?")!!.open.size)
        assertEquals(1, release("open" to true, "devices" to listOf(device("Akku", "Akku", "neuer_zustand")))!!.open.size)
    }
}
