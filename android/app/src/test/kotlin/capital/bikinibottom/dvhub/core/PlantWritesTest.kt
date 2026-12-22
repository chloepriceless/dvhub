package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.OverrideOutcome
import capital.bikinibottom.dvhub.plant.WriteOutcome
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.ZoneId

/** Kleine Anlage mit den Schaltern und dem Wochenplan des Autos. Zeichnet die Anfragen auf. */
@OptIn(ExperimentalCoroutinesApi::class)
class PlantWritesTest {
    private class Box : PlantConnection {
        private val sink = Channel<LinkEvent>(Channel.UNLIMITED)
        override val events = sink.receiveAsFlow()
        override val route = LinkRoute("ws://x", LinkRoute.Kind.LAN)
        var optimize = false
        var plugged = true
        var week: List<JsonElement> = emptyList()
        var getStatus = 200
        var readMs = 0L

        /** Antwort auf den Befehl; null: 200 und übernommen. */
        var onWrite: (() -> LinkResponse)? = null
        var onSchedule: suspend (String) -> LinkResponse = { LinkResponse(404, jsonOf()) }
        val log = ArrayList<String>()
        val bodies = ArrayList<JsonElement?>()

        init { sink.trySend(LinkEvent.Connected(jsonOf("t" to "welcome"))) }

        override suspend fun isSessionReady() = true
        override suspend fun subscribe(live: Boolean, intervalMs: Int) = Unit
        override suspend fun fetchMailbox(timeoutMs: Long) = emptyList<MailboxItem>()
        override suspend fun ackMailbox(ids: List<String>) = Unit
        override suspend fun close() { sink.close() }
        override suspend fun request(
            method: String, path: String, body: JsonElement?, timeoutMs: Long, gate: SendGate?,
        ): LinkResponse {
            if (path.startsWith("/api/schedule")) return onSchedule(path)
            if (!path.startsWith("/api/ev")) return LinkResponse(404, jsonOf())
            if (method == "GET") {
                val answer = LinkResponse(
                    getStatus,
                    jsonOf(
                        "ok" to true, "optimizeEv" to optimize, "onlyWhenPlugged" to plugged,
                        "departure" to jsonOf("weeklyDepartures" to week),
                    ),
                )
                log += "GET"
                delay(readMs)
                return answer
            }
            if (gate?.pass() == false) throw LinkException.NotSent()
            log += "$method $path"
            bodies += body
            onWrite?.let { return it() }
            body["optimizeEv"].bool?.let { optimize = it }
            body["onlyWhenPlugged"].bool?.let { plugged = it }
            return LinkResponse(200, jsonOf("ok" to true))
        }
    }

    private fun TestScope.connect(box: Box, afterMs: Long = 0): SystemController {
        val credentials = LinkCredentials(
            "pub", "box", "Anlage", "dev", "Handy", listOf("read", "control"), jsonOf(), "mk", null, emptyList(), "ref",
        )
        val c = SystemController(
            credentials,
            object : PlantDialer {
                override val confirmsOnDevice = true
                override fun routes(credentials: LinkCredentials) = listOf(box.route)
                override fun prepare(credentials: LinkCredentials) = Connect { delay(afterMs); box }
            },
            object : MailboxStorage {
                override fun load(boxId: String) = MailboxState()
                override fun save(boxId: String, state: MailboxState) = true
            },
            backgroundScope, { testScheduler.currentTime },
        )
        c.start()
        runCurrent()
        return c
    }

    private fun TestScope.run(c: SystemController, work: suspend PlantAccess.() -> WriteFeedback): WriteFeedback {
        c.writes.start("x", work = work)
        advanceTimeBy(60_000)
        runCurrent()
        assertNull(c.writes.state.value.running)
        return c.writes.state.value.feedback.getValue("x")
    }

    private val shown get() = { c: SystemController -> c.state.value.extras.ev }

    @Test
    fun aSwitchIsSavedAtOnceAndReadBack() = runTest {
        val box = Box()
        val c = connect(box)
        val r = run(c) { setEvSwitch(EvSwitch.OPTIMIZE, on = true, seen = false, c::adoptEv) }
        assertEquals(listOf("GET", "POST /api/ev", "GET"), box.log)
        assertEquals(listOf(jsonOf("optimizeEv" to true)), box.bodies)
        assertTrue(r.text, r.ok)
        assertEquals(true, shown(c)?.optimizeEv)

        box.log.clear()
        box.bodies.clear()
        assertTrue(run(c) { setEvSwitch(EvSwitch.ONLY_WHEN_PLUGGED, on = false, seen = true, c::adoptEv) }.ok)
        assertEquals(listOf(jsonOf("onlyWhenPlugged" to false)), box.bodies)
        assertEquals(false, shown(c)?.onlyWhenPlugged)
    }

    @Test
    fun aSwitchThatChangedMeanwhileSendsNothing() = runTest {
        val box = Box().apply { optimize = true }
        val c = connect(box)
        val r = run(c) { setEvSwitch(EvSwitch.OPTIMIZE, on = false, seen = false, c::adoptEv) }
        assertFalse(r.ok)
        assertEquals(listOf("GET"), box.log)
        assertEquals("angezeigt ist der Stand der Anlage", true, shown(c)?.optimizeEv)
    }

    @Test
    fun aRefusedOrIgnoredSwitchIsAnErrorAndShowsThePlantState() = runTest {
        val pro = Box().apply { onWrite = { LinkResponse(403, jsonOf("error" to "pro_required")) } }
        val c = connect(pro)
        assertEquals(
            WriteFeedback(false, WriteOutcome.ProRequired.message),
            run(c) { setEvSwitch(EvSwitch.OPTIMIZE, on = true, seen = false, c::adoptEv) },
        )
        assertEquals(false, shown(c)?.optimizeEv)

        val ignored = Box().apply { onWrite = { LinkResponse(200, jsonOf("ok" to true)) } }
        val d = connect(ignored)
        assertFalse("200 ohne Wirkung ist kein Erfolg", run(d) { setEvSwitch(EvSwitch.OPTIMIZE, true, false, d::adoptEv) }.ok)

        val unreadable = Box().apply { getStatus = 503 }
        val e = connect(unreadable)
        assertFalse(run(e) { setEvSwitch(EvSwitch.OPTIMIZE, true, false, e::adoptEv) }.ok)
        assertEquals("ohne frischen Stand kein Befehl", listOf("GET"), unreadable.log)
    }

    @Test
    fun aCommandWithoutAnswerIsNeverRepeatedAndSaysSo() = runTest {
        val box = Box().apply { onWrite = { throw LinkException.Timeout() } }
        val c = connect(box)
        val body = EVEdit.chargeNow(7000.0, 30)
        val r = run(c) { overrideEv(OverrideOutcome.Action.CHARGE, body, c::adoptEv) }
        assertFalse(r.ok)
        assertTrue(r.text, "offen" in r.text && "nichts gesendet" !in r.text)
        assertEquals(listOf("POST /api/ev/override"), box.log)
    }

    /** App verlassen oder Anlage gewechselt, bevor der Befehl übergeben ist: Er verfällt endgültig. */
    @Test
    fun anUnsentCommandIsDroppedAndNeverCatchesUp() = runTest {
        val box = Box()
        val c = connect(box, afterMs = 5_000)
        c.writes.start("x") { saveEv(EVEdit.clearOnce(), c::adoptEv) }
        runCurrent()
        c.writes.drop()
        assertTrue("nichts gesendet" in c.writes.state.value.feedback.getValue("x").text)
        advanceTimeBy(60_000)
        assertEquals(emptyList<JsonElement?>(), box.bodies)
    }

    @Test
    fun anUnsentCommandExpiresAfterFifteenSeconds() = runTest {
        val box = Box()
        val c = connect(box, afterMs = 16_000)
        assertTrue("nichts gesendet" in run(c) { saveEv(EVEdit.clearOnce(), c::adoptEv) }.text)
        // Auch wenn das Lesen davor hängt.
        val slow = Box().apply { readMs = 18_000 }
        val d = connect(slow)
        assertFalse(run(d) { setEvSwitch(EvSwitch.OPTIMIZE, true, false, d::adoptEv) }.ok)
        assertEquals(emptyList<JsonElement?>(), box.bodies + slow.bodies)
    }

    @Test
    fun onlyOneCommandAtATime() = runTest {
        val box = Box()
        val c = connect(box)
        c.writes.start("a") { saveEv(EVEdit.clearOnce(), c::adoptEv) }
        c.writes.start("b") { saveEv(EVEdit.clearOnce(), c::adoptEv) }
        advanceTimeBy(1_000)
        assertEquals(1, box.bodies.size)
        assertEquals(setOf("a"), c.writes.state.value.feedback.keys)
    }

    /** Ein Abruf, der vor dem Speichern begann, bringt den alten Schalter nicht zurück. */
    @Test
    fun anOlderReadDoesNotOverwriteTheSavedSwitch() = runTest {
        val box = Box().apply { readMs = 3_000 }
        val c = connect(box)
        val old = listOf(
            backgroundScope.launch { c.refreshEv() },
            backgroundScope.launch { c.refreshExtras(ZoneId.of("UTC"), force = true) },
        )
        runCurrent()
        box.readMs = 0
        assertTrue(run(c) { setEvSwitch(EvSwitch.OPTIMIZE, true, false, c::adoptEv) }.ok)
        advanceTimeBy(60_000)
        assertTrue(old.all { it.isCompleted })
        assertEquals(true, shown(c)?.optimizeEv)
    }

    @Test
    fun aWeekRowThatChangedMeanwhileClosesTheEditorAndSendsNothing() = runTest {
        val row = jsonOf("day" to 1, "departure" to "07:00")
        val box = Box().apply { week = listOf(row) }
        val c = connect(box)
        c.adoptEv(evOf(box.request("GET", "/api/ev", null, 0, null))!!)
        val form = capital.bikinibottom.dvhub.ui.ev.WeekForm.of(shown(c)!!.week.single(), shown(c)!!).copy(departure = "08:00")
        box.week = listOf(jsonOf("day" to 1, "departure" to "06:30"))
        val r = run(c) { saveEvWeek(form::change, c::adoptEv) }
        assertFalse(r.ok)
        assertTrue(r.closesEditor)
        assertEquals(emptyList<JsonElement?>(), box.bodies)
        assertEquals("06:30", shown(c)!!.week.single().departure)

        box.week = listOf(row)
        assertTrue(run(c) { saveEvWeek(form::change, c::adoptEv) }.ok)
        assertEquals(1, box.bodies.size)
    }

    /** Ältere Stände geben die Börsenautomatik nicht frei. Der Zeitplan bleibt trotzdem bedienbar. */
    @Test
    fun theScheduleWorksWithoutTheAutomation() = runTest {
        val box = Box()
        val c = connect(box)
        c.refreshSchedule()
        assertNull("kein Zeitplan, keine Karte", c.state.value.board)
        box.onSchedule = { if (it == SCHEDULE_PATH) LinkResponse(200, jsonOf("n" to 1)) else LinkResponse(403, jsonOf()) }
        c.refreshSchedule()
        assertEquals(ScheduleBoard(jsonOf("n" to 1), null), c.state.value.board)
        box.onSchedule = { LinkResponse(503, jsonOf()) }
        c.refreshSchedule()
        assertEquals("der letzte Stand bleibt", jsonOf("n" to 1), c.state.value.board?.schedule)
    }

    @Test
    fun anOlderScheduleReadDoesNotReplaceANewerOne() = runTest {
        val box = Box()
        val c = connect(box)
        var reads = 0
        box.onSchedule = {
            if (it == SCHEDULE_PATH) { val n = ++reads; if (n == 1) delay(5_000); LinkResponse(200, jsonOf("n" to n)) } else LinkResponse(403, jsonOf())
        }
        val slow = launch { c.refreshSchedule() }
        runCurrent()
        c.refreshSchedule()
        slow.join()
        assertEquals(jsonOf("n" to 2), c.state.value.board?.schedule)
    }
}
