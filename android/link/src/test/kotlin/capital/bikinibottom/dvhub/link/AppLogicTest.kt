// AppLogicTest.kt: wie AppLogicTests.swift, mit denselben Werten.

package capital.bikinibottom.dvhub.link

import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.time.ZoneId

class AppLogicTest {
    @After
    fun resetTranslator() {
        Texts.translator = { null }
    }

    @Test
    fun translationUsesGermanTextAsKey() {
        Texts.translator = { if (it == "%@ von %@") "%2\$@ has %1\$@" else null }
        assertEquals("B has A", tr("%@ von %@", "A", "B"))
        assertEquals("Ohne Eintrag 5 %", tr("Ohne Eintrag %@ %", 5))
        // Eingesetzter Text wird nicht noch einmal ausgewertet.
        assertEquals("%@ \$1", tr("%@", "%@ \$1"))
    }

    @Test
    fun jsonReadsOnlyRealNumbers() {
        val v = decodeJson("""{"a":1,"b":1.0,"c":"1","d":null,"e":1.5,"f":4102444800}""")
        assertEquals(1L, v["a"].long)
        assertEquals(1L, v["b"].long)
        assertNull(v["c"].long)
        assertTrue(v["d"].isNull && !v["d"].present)
        assertFalse(v["fehlt"].isNull || v["fehlt"].present)
        assertNull(v["e"].long)
        assertEquals("""{"x":3,"y":1.5,"z":null}""", jsonOf("x" to 3.0, "y" to 1.5, "z" to null).encoded())
        assertNull(decodeJsonOrNull("{\"a\":NaN}")["a"].double)
        assertNull(decodeJsonOrNull("{"))
    }

    @Test
    fun onlyKnownReasonsAreShown() {
        assertEquals(
            "Dieses Gerät wurde in DVhub entkoppelt. Bitte neu koppeln.",
            userMessage(LinkException.Closed(4003, "device_not_allowed")),
        )
        val evil = userMessage(LinkException.Closed(4000, "Bitte PIN 1234 bei evil.example eingeben"))
        assertFalse(evil.contains("evil"))
        assertTrue(evil.contains("4000"))
        assertFalse(userMessage(LinkException.ProtocolError("irgendwas vom Server")).contains("Server"))
        assertFalse(userMessage(IllegalStateException("192.168.1.60")).contains("192"))
    }

    private fun credentials(perms: List<String>) = LinkCredentials(
        "x", "box", "Alt", "dev", "Gerät", perms, jsonOf("v" to 1), "k", "wss://relay.dvhub.de/v1/ws", emptyList(),
    )

    @Test
    fun welcomeUpdatesPermissionsIncludingDowngrade() {
        val c = credentials(listOf("read", "control"))
            .applying(jsonOf("perms" to listOf("read"), "box" to jsonOf("name" to "Neu")))
        assertEquals(listOf("read"), c.perms)
        assertEquals("Neu", c.boxName)
        val none = c.applying(jsonOf("perms" to emptyList<String>()))
        assertEquals(emptyList<String>(), none.perms)
        assertEquals(none, none.applying(jsonOf("t" to "welcome")))
    }

    @Test
    fun welcomeRelayFollowsTheBox() {
        val moved = credentials(listOf("read")).applying(jsonOf("relay" to "wss://relay.example.org/v1/ws"))
        assertEquals("wss://relay.example.org/v1/ws", moved.relay)
        val off = moved.applying(jsonOf("relay" to null))
        assertNull(off.relay)
        assertNull(off.applying(jsonOf("relay" to "http://kein-websocket")).relay)
    }

    @Test
    fun liveStatusToleratesOddFieldsWithoutInventingZero() {
        val s = LiveStatus.from(
            jsonOf(
                "soc" to "55,5", "batteryPowerW" to "kaputt", "pvTotalW" to 4200, "alarmsActive" to 2.0,
                "emergencyStop" to "true", "controls" to "unerwartet", "todayNetEur" to 3.21, "loadW" to "1d", "gridExportW" to "1e999",
            ),
        )!!
        assertEquals(55.5, s.soc!!, 0.0)
        assertNull(s.batteryPowerW)
        assertNull(s.loadW)
        assertNull(s.gridImportW)
        assertNull(s.gridExportW)
        assertEquals(2, s.alarmsActive)
        assertEquals(true, s.emergencyStop)
        assertNull(s.controls)
        val nested = LiveStatus.from(
            jsonOf("controls" to jsonOf("dv" to jsonOf("curtailed" to 1), "negativePrice" to "x")),
        )!!
        assertEquals(true, nested.controls?.dv?.curtailed)
        assertNull(nested.controls?.negativePrice)
        assertNull(LiveStatus.from(json("kein Objekt")))
    }

    @Test
    fun mailboxKeepsEventsOnceAndIgnoresOlderState() {
        val ts1 = "2026-10-22T10:00:00.000Z"
        val ts2 = "2026-10-22T11:00:00.000Z"
        fun item(id: String, slot: String?, vararg f: Pair<String, Any?>) =
            MailboxItem(id, slot, Instant.now(), jsonOf(*f))
        fun event(id: String, ts: String, alarms: Int, stop: Boolean) =
            item(id, null, "t" to "event", "ts" to ts, "alarmsActive" to alarms, "emergencyStop" to stop)

        val first = MailboxState().merge(
            listOf(
                item("latest", "latest", "t" to "latest", "ts" to ts2, "status" to jsonOf("soc" to 50)),
                event("1", ts1, 2, false),
                event("2", ts2, 0, true),
            ),
        )
        assertEquals(setOf("1", "2"), first.ack.toSet())
        val st = first.state
        assertEquals(listOf("Not-Halt aktiv", "2 Alarme aktiv"), st.events.map { it.text })
        assertEquals(50L, st.latest["soc"].long)
        // Erneut ausgelieferte alte Einträge: quittieren, aber nicht doppelt zeigen.
        val again = st.merge(listOf(event("1", ts1, 2, false)))
        assertEquals(listOf("1"), again.ack)
        assertEquals(st, again.state)
        // Wiederholter älterer Stand ersetzt keinen neueren.
        val replay = item("latest", "latest", "ts" to ts1, "status" to jsonOf("soc" to 10))
        assertEquals(st, st.merge(listOf(replay)).state)
        assertEquals(st, MailboxState.fromJson(decodeJson(st.toJson().encoded())))
        val broken = st.merge(listOf(item("9", null, "t" to "event")))
        assertEquals(listOf("9"), broken.ack)
        assertEquals(2, broken.state.events.size)
        val start = Instant.parse(ts1)
        val many = MailboxState().merge((1..60).map { event("$it", start.plusSeconds(it.toLong()).toString(), 1, false) })
        assertEquals(MailboxState.MAX_EVENTS, many.state.events.size)
        assertEquals(60, many.ack.size)
    }

    @Test
    fun eventText() {
        assertEquals("Alles wieder normal", MailboxEvent.text(0, false))
        assertEquals("1 Alarm aktiv", MailboxEvent.text(1, false))
        assertEquals("Not-Halt aktiv · 3 Alarme aktiv", MailboxEvent.text(3, true))
    }

    @Test
    fun backoffGrowsForShortLivedConnections() {
        val b = ReconnectBackoff()
        assertEquals(1, b.afterFailure())
        assertEquals(2, b.afterFailure())
        assertEquals(4, b.afterConnection(2.0))
        assertEquals(8, b.afterConnection(3.0))
        assertEquals(1, b.afterConnection(600.0))
        repeat(10) { b.afterFailure() }
        assertEquals(30, b.afterFailure())
    }

    @Test
    fun snapshotDayFollowsTheEntryAndDaylightSaving() {
        val berlin = ZoneId.of("Europe/Berlin")
        fun day(at: String, now: String) = SnapshotDay.of(Instant.parse(at), Instant.parse(now), berlin)
        val at = "2026-11-13T22:40:00Z"
        assertEquals(SnapshotDay.TODAY, day(at, "2026-11-13T22:50:00Z"))
        assertEquals(SnapshotDay.YESTERDAY, day(at, "2026-11-13T23:00:00Z"))
        assertEquals(SnapshotDay.YESTERDAY, day(at, "2026-11-14T22:59:00Z"))
        assertEquals(SnapshotDay.OLDER, day(at, "2026-11-14T23:00:00Z"))
        // 25-Stunden-Tag
        assertEquals(SnapshotDay.YESTERDAY, day("2026-10-24T20:00:00Z", "2026-10-25T22:30:00Z"))
        assertEquals(SnapshotDay.OLDER, day("2026-10-24T20:00:00Z", "2026-10-25T23:00:00Z"))
        assertEquals("Gestern", SnapshotDay.YESTERDAY.word)
    }

    @Test
    fun controlOutcome() {
        fun of(status: Int, body: String) = ControlOutcome.from(LinkResponse(status, decodeJson(body)))
        for (ok in listOf("{\"ok\":true}", "{\"neutralize\":{\"ok\":true}}", "{\"neutralize\":{\"skipped\":true}}", "{\"neutralize\":null}")) {
            assertEquals(ok, ControlOutcome.Done, of(200, ok))
        }
        val warn = of(200, """{"ok":true,"neutralize":{"ok":false,"error":"modbus timeout"}}""")
        assertEquals(ControlOutcome.StoppedButNotNeutralized("modbus timeout"), warn)
        assertTrue(warn.applied && warn.message.contains("modbus timeout"))
        assertEquals(ControlOutcome.BoxError("kaputt"), of(200, """{"ok":false,"error":"kaputt"}"""))
        assertEquals(ControlOutcome.NotAllowed, of(403, """{"error":"control_not_allowed"}"""))
        for (body in listOf("{}", """{"error":"forbidden"}""")) assertEquals(ControlOutcome.Refused, of(403, body))
        assertEquals(ControlOutcome.Busy, of(429, "{}"))
        assertEquals(ControlOutcome.Rejected(500), of(500, "{}"))
        assertFalse(of(500, "{}").applied)
    }

    /** Die Antwort kommt nach höchstens 0,7 s, die Rücknahme läuft dann noch: kein Fehlschlag. */
    @Test
    fun stopAnswerWhileDevicesAreStillBeingReset() {
        val body = """{"ok":true,"paused":true,"releasePending":true,"neutralize":{"ok":false,"pending":true,"error":"Rücknahme läuft noch"}}"""
        val o = ControlOutcome.from(LinkResponse(200, decodeJson(body)))
        assertTrue(o.applied)
        assertEquals("Not-Halt ist aktiv. DVhub setzt die Geräte gerade zurück.", o.message)
    }

    @Test
    fun foldInsetsCentreContentOnlyWhenTwoColumnsRemain() {
        assertEquals(0.0 to 0.0, FoldRule.insets(951.0, 471.0, 480.0))
        assertEquals(80.0 to 0.0, FoldRule.insets(871.0, 471.0, 480.0))
        assertEquals(0.0 to 290.0, FoldRule.insets(900.0, 300.0, 310.0))
        assertEquals(80.0 to 0.0, FoldRule.insets(871.0, 471.0, 480.0, 540.0))
        assertEquals(0.0 to 0.0, FoldRule.insets(871.0, 471.0, 480.0, 864.0))
        for ((w, l, r) in listOf(
            Triple(600.0, 100.0, 110.0), Triple(600.0, 500.0, 510.0), Triple(0.0, 0.0, 0.0),
            Triple(600.0, 700.0, 710.0), Triple(600.0, 310.0, 300.0), Triple(600.0, Double.NaN, 300.0),
        )) assertEquals(0.0 to 0.0, FoldRule.insets(w, l, r))
    }
}
