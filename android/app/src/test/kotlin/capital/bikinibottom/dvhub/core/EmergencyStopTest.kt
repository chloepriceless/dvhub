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
import capital.bikinibottom.dvhub.link.jsonOf
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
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

@OptIn(ExperimentalCoroutinesApi::class)
class EmergencyStopTest {
    private val sent = ArrayList<String>()

    /** Antwort auf den Befehl und der Zustand, den die Anlage danach meldet (null: antwortet nicht). */
    private inner class Box(
        private val ready: Boolean = true,
        private val onCommand: () -> LinkResponse,
        private val state: () -> Boolean?,
        private val answerAfterMs: Long = 0,
        /** So lange braucht die Verbindung bis zur Übergabe, auch wenn der Aufrufer abbricht. */
        private val handOverAfterMs: Long = 0,
        /** Scheitert vor der Übergabe, obwohl die Sitzung steht. */
        private val refuses: Boolean = false,
    ) : PlantConnection {
        private val sink = Channel<LinkEvent>(Channel.UNLIMITED)
        override val events = sink.receiveAsFlow()
        override val route = LinkRoute("ws://x", LinkRoute.Kind.LAN)

        init {
            if (ready) sink.trySend(LinkEvent.Connected(jsonOf("t" to "welcome")))
        }

        override suspend fun isSessionReady() = ready
        override suspend fun subscribe(live: Boolean, intervalMs: Int) = Unit
        override suspend fun fetchMailbox(timeoutMs: Long) = emptyList<MailboxItem>()
        override suspend fun ackMailbox(ids: List<String>) = Unit
        override suspend fun close() { sink.close() }
        override suspend fun request(
            method: String, path: String, body: JsonElement?, timeoutMs: Long, gate: SendGate?,
        ): LinkResponse {
            if (refuses) throw LinkException.BoxOffline()
            if (gate != null) withContext(NonCancellable) { delay(handOverAfterMs) }
            if (gate != null && !gate.pass()) throw LinkException.NotSent()
            if (method == "POST") {
                sent += path
                delay(answerAfterMs)
                return onCommand()
            }
            val active = state() ?: throw LinkException.Timeout()
            return LinkResponse(200, jsonOf("emergencyStop" to jsonOf("active" to active)))
        }
    }

    private fun ok(vararg f: Pair<String, Any?>) = LinkResponse(200, jsonOf("ok" to true, *f))

    /** `connectAfterMs`: So lange dauert es, bis die Verbindung (wieder) steht. */
    private fun TestScope.stop(box: Box, connectAfterMs: Long = 0): EmergencyStop {
        val credentials = LinkCredentials(
            "pub", "box", "Anlage", "dev", "Handy", listOf("read", "control"), jsonOf(), "mk", null, emptyList(), "ref",
        )
        val controller = SystemController(
            credentials,
            object : PlantDialer {
                override val confirmsOnDevice = true
                override fun routes(credentials: LinkCredentials) = listOf(box.route)
                override fun prepare(credentials: LinkCredentials) = Connect {
                    delay(connectAfterMs)
                    box
                }
            },
            object : MailboxStorage {
                override fun load(boxId: String) = MailboxState()
                override fun save(boxId: String, state: MailboxState) = true
            },
            backgroundScope,
            { testScheduler.currentTime },
        )
        controller.start()
        runCurrent()
        return controller.emergencyStop
    }

    /** Startet wie die Oberfläche und wartet auf das Ergebnis. */
    private fun EmergencyStop.runTo(test: TestScope, active: Boolean): StopResult {
        start(active)
        test.advanceTimeBy(120_000)
        test.runCurrent()
        return operation.value.result!!
    }

    @Test
    fun notSentAnsweredAndNoAnswerAreDifferent() = runTest {
        val silent = { throw LinkException.Timeout() }
        val expected = listOf(true, false).map { "auslösen=$it: ANSWERED, NO_ANSWER, NOT_SENT; 2 gesendet; Texte richtig=true" }
        assertEquals(
            expected,
            listOf(true, false).map { activate ->
                sent.clear()
                val answered = stop(Box(onCommand = { ok() }, state = { activate })).runTo(this, activate)
                val noAnswer = stop(Box(onCommand = silent, state = { null })).runTo(this, activate)
                // Verbunden, aber die Grenze hält: verworfen, bevor etwas übergeben wurde.
                val gone = Box(onCommand = { ok() }, state = { null }, refuses = true)
                val notSent = stop(gone).runTo(this, activate)
                val kinds = listOf(answered, noAnswer, notSent).joinToString { it.delivery.name }
                val texts = "offen" in noAnswer.message && "nicht gesendet" !in noAnswer.message &&
                    "nicht gesendet" in notSent.message && "offen" !in notSent.message
                "auslösen=$activate: $kinds; ${sent.size} gesendet; Texte richtig=$texts"
            },
        )
    }

    @Test
    fun waitingSaysNotYetTriggeredAndCanBeDropped() = runTest {
        val seen = listOf(true, false).map { activate ->
            sent.clear()
            val box = Box(onCommand = { ok() }, state = { activate }, answerAfterMs = 2_000)
            val stop = stop(box, connectAfterMs = 5_000)
            stop.start(activate)
            val waiting = stop.operation.value.phase
            stop.drop()
            advanceTimeBy(60_000)
            val dropped = stop.operation.value.result!!
            assertTrue(dropped.message, dropped.message.contains(if (activate) "nicht ausgelöst" else "nicht aufgehoben"))
            val before = "$waiting ${dropped.delivery} $sent"
            // Ein gesendeter Befehl lässt sich nicht mehr verwerfen.
            stop.start(activate)
            runCurrent()
            val sending = stop.operation.value.phase
            stop.drop()
            advanceTimeBy(60_000)
            "$before, $sending ${stop.operation.value.result?.delivery} $sent"
        }
        assertEquals(
            listOf(true to "stop", false to "resume").map { (active, path) ->
                "${StopPhase.Waiting(active)} NOT_SENT [], ${StopPhase.Sending(active)} ANSWERED [/api/control/$path]"
            },
            seen,
        )
    }

    /** Der verworfene erste Versuch meldet sich verspätet. Das darf den zweiten nicht berühren. */
    @Test
    fun aDroppedAttemptNeverTouchesTheNextOne() = runTest {
        val seen = listOf(true, false).map { second ->
            sent.clear()
            val stop = stop(Box(onCommand = { ok() }, state = { true }, handOverAfterMs = 1_000))
            stop.start(!second)
            advanceTimeBy(500)
            stop.drop()
            stop.start(second)
            advanceTimeBy(700)
            runCurrent()
            // Der erste ist beendet, der zweite wartet noch und lässt sich verwerfen.
            val phase = stop.operation.value.phase
            stop.drop()
            advanceTimeBy(60_000)
            "$phase, gesendet $sent"
        }
        assertEquals(listOf(true, false).map { "${StopPhase.Waiting(it)}, gesendet []" }, seen)
    }

    @Test
    fun successIsOnlyReportedAfterThePlantConfirmsIt() = runTest {
        val r = stop(Box(onCommand = { ok() }, state = { true })).runTo(this, true)
        assertTrue(r.ok)
        assertEquals(true, r.confirmed)
        assertEquals(listOf("/api/control/stop"), sent)
    }

    @Test
    fun acceptedButUnconfirmedStopIsNotReportedAsActive() = runTest {
        for (state in listOf<Boolean?>(null, false)) {
            val r = stop(Box(onCommand = { ok() }, state = { state })).runTo(this, true)
            assertFalse(r.ok)
            assertEquals(state, r.confirmed)
            assertFalse(r.message, r.message.contains("ist aktiv"))
        }
        assertEquals("je Versuch genau einmal", 2, sent.size)
    }

    @Test
    fun silenceIsOpenUntilThePlantAnswersAndNeverSentTwice() = runTest {
        val silent = { throw LinkException.Timeout() }
        val open = stop(Box(onCommand = silent, state = { null })).runTo(this, true)
        assertFalse(open.ok)
        assertNull(open.confirmed)
        assertTrue(open.message, open.message.contains("offen"))
        val confirmed = stop(Box(onCommand = silent, state = { true })).runTo(this, true)
        assertTrue(confirmed.ok)
        val notApplied = stop(Box(onCommand = silent, state = { false })).runTo(this, true)
        assertFalse(notApplied.ok)
        assertTrue(notApplied.message, notApplied.message.contains("nicht aktiv"))
        assertEquals(3, sent.size)
    }

    /** Nach einem Befehl ohne Antwort liest erst die neue Verbindung den Zustand. */
    @Test
    fun stateIsReadOnANewConnectionAndTheResultStaysWithoutAnswer() = runTest {
        val silent = { throw LinkException.Timeout() }
        var reads = 0
        val seen = listOf(true, false).map { activate ->
            reads = 0
            // Die erste Abfrage trifft noch die getrennte alte Verbindung.
            val box = Box(onCommand = silent, state = { if (++reads < 4) null else activate })
            val r = stop(box).runTo(this, activate)
            val text = "keine Antwort" in r.message
            "auslösen=$activate: bestätigt=${r.confirmed} ${r.delivery}, Text richtig=$text"
        }
        assertEquals(listOf(true, false).map { "auslösen=$it: bestätigt=$it NO_ANSWER, Text richtig=true" }, seen)
        assertEquals(2, sent.size)
    }

    @Test
    fun warningAboutTheInverterIsNeverHidden() = runTest {
        val answer = ok("neutralize" to jsonOf("ok" to false, "error" to "modbus timeout"))
        val r = stop(Box(onCommand = { answer }, state = { true })).runTo(this, true)
        assertFalse(r.ok)
        assertEquals(true, r.confirmed)
        assertTrue(r.message.contains("modbus timeout"))
    }

    /** DVhub 1.1 antwortet nach höchstens 0,7 s, die Geräte werden dann noch zurückgesetzt. */
    @Test
    fun devicesStillBeingResetAreNotAFailure() = runTest {
        val answer = ok("releasePending" to true, "neutralize" to jsonOf("ok" to false, "pending" to true))
        val r = stop(Box(onCommand = { answer }, state = { true })).runTo(this, true)
        assertTrue(r.message, r.ok)
        assertEquals("Die Anlage bestätigt: Not-Halt ist aktiv. DVhub setzt die Geräte gerade zurück.", r.message)
        val unconfirmed = stop(Box(onCommand = { answer }, state = { null })).runTo(this, true)
        assertFalse("ohne Bestätigung der Anlage kein Erfolg", unconfirmed.ok)
    }

    @Test
    fun withoutSessionNothingIsSentAndTheMessageSaysSo() = runTest {
        val r = stop(Box(ready = false, onCommand = { ok() }, state = { null })).runTo(this, true)
        assertFalse(r.ok)
        assertTrue(sent.isEmpty())
        assertFalse("Nichts gesendet, also nichts offen", r.message.contains("offen"))
    }

    /**
     * Codex db192c63 (P1): Auf Android 9 ist die PIN-Abfrage eine eigene Seite. Die App trennt
     * sich währenddessen und verbindet sich danach neu. Der bestätigte Befehl muss trotzdem
     * genau einmal ankommen.
     */
    @Test
    fun confirmedCommandWaitsForTheReconnectAndIsSentOnce() = runTest {
        val seen = listOf(true, false).map { activate ->
            sent.clear()
            val stop = stop(Box(onCommand = { ok() }, state = { activate }), connectAfterMs = 3_000)
            assertTrue("noch getrennt", sent.isEmpty())
            stop.runTo(this, activate).ok to sent.toList()
        }
        assertEquals(listOf(true to listOf("/api/control/stop"), true to listOf("/api/control/resume")), seen)
    }

    /** Codex db192c63 (P2): Drehen oder Wegnavigieren darf ein laufendes Ergebnis nicht verlieren. */
    @Test
    fun resultSurvivesTheViewAndASecondTapSendsNothing() = runTest {
        val seen = listOf(true, false).map { activate ->
            sent.clear()
            val stop = stop(Box(onCommand = { ok() }, state = { activate }, answerAfterMs = 5_000))
            val view = launch { stop.start(activate) }
            view.join()
            advanceTimeBy(1_000)
            assertTrue(stop.operation.value.running)
            // Die Ansicht ist weg, eine neue tippt noch einmal, auch auf das Gegenteil.
            stop.start(activate)
            stop.start(!activate)
            stop.notConfirmed()
            assertTrue("laufender Befehl wird nicht überschrieben", stop.operation.value.running)
            advanceTimeBy(30_000)
            runCurrent()
            assertFalse(stop.operation.value.running)
            "$sent bestätigt=${stop.operation.value.result?.confirmed}"
        }
        assertEquals(
            listOf("[/api/control/stop] bestätigt=true", "[/api/control/resume] bestätigt=false"), seen,
        )
    }

    /** Nach Ablauf der Wartezeit ist klar: nie gesendet. Auch eine spätere Verbindung ändert nichts. */
    @Test
    fun afterTheDeadlineNothingIsEverSent() = runTest {
        val wrong = ArrayList<String>()
        for (activate in listOf(true, false)) {
            sent.clear()
            val stop = stop(Box(onCommand = { ok() }, state = { !activate }), connectAfterMs = 40_000)
            stop.start(activate)
            advanceTimeBy(16_000)
            val message = stop.operation.value.result?.message
            if (message?.contains("nicht gesendet") != true) wrong += "auslösen=$activate: nach der Frist „$message“"
            if (message?.contains("offen") == true) wrong += "auslösen=$activate: nie gesendet ist nicht „offen“"
            advanceTimeBy(300_000)
            if (sent.isNotEmpty()) wrong += "auslösen=$activate: verspätet $sent"
        }
        assertEquals("", wrong.joinToString("\n"))
    }

    @Test
    fun notConfirmedSendsNothing() = runTest {
        val stop = stop(Box(onCommand = { ok() }, state = { false }))
        stop.notConfirmed()
        advanceTimeBy(30_000)
        assertTrue(sent.isEmpty())
        assertEquals("Nicht bestätigt. Es wurde nichts gesendet.", stop.operation.value.result?.message)
    }

    @Test
    fun releaseIsConfirmedTheSameWay() = runTest {
        val r = stop(Box(onCommand = { ok() }, state = { false })).runTo(this, false)
        assertTrue(r.ok)
        assertEquals(listOf("/api/control/resume"), sent)
        val denied = LinkResponse(403, jsonOf("error" to "control_not_allowed"))
        assertFalse(stop(Box(onCommand = { denied }, state = { false })).runTo(this, false).ok)
    }
}
