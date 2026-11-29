package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.jsonOf
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.test.TestScope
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
        override suspend fun request(method: String, path: String, body: JsonElement?, timeoutMs: Long): LinkResponse {
            if (method == "POST") {
                sent += path
                return onCommand()
            }
            val active = state() ?: throw LinkException.Timeout()
            return LinkResponse(200, jsonOf("emergencyStop" to jsonOf("active" to active)))
        }
    }

    private fun ok(vararg f: Pair<String, Any?>) = LinkResponse(200, jsonOf("ok" to true, *f))

    private fun TestScope.stop(box: Box): EmergencyStop {
        val credentials = LinkCredentials(
            "pub", "box", "Anlage", "dev", "Handy", listOf("read", "control"), jsonOf(), "mk", null, emptyList(), "ref",
        )
        val controller = SystemController(
            credentials,
            object : PlantDialer {
                override val confirmsOnDevice = true
                override fun routes(credentials: LinkCredentials) = listOf(box.route)
                override fun prepare(credentials: LinkCredentials) = Connect { box }
            },
            object : MailboxStorage {
                override fun load(boxId: String) = MailboxState()
                override fun save(boxId: String, state: MailboxState) = true
            },
            backgroundScope,
        )
        controller.start()
        runCurrent()
        return EmergencyStop(controller)
    }

    @Test
    fun successIsOnlyReportedAfterThePlantConfirmsIt() = runTest {
        val r = stop(Box(onCommand = { ok() }, state = { true })).switch(true)
        assertTrue(r.ok)
        assertEquals(true, r.confirmed)
        assertEquals(listOf("/api/control/stop"), sent)
    }

    @Test
    fun acceptedButUnconfirmedStopIsNotReportedAsActive() = runTest {
        for (state in listOf<Boolean?>(null, false)) {
            val r = stop(Box(onCommand = { ok() }, state = { state })).switch(true)
            assertFalse(r.ok)
            assertEquals(state, r.confirmed)
            assertFalse(r.message, r.message.contains("ist aktiv"))
        }
        assertEquals("je Versuch genau einmal", 2, sent.size)
    }

    @Test
    fun silenceIsOpenUntilThePlantAnswersAndNeverSentTwice() = runTest {
        val silent = { throw LinkException.Timeout() }
        val open = stop(Box(onCommand = silent, state = { null })).switch(true)
        assertFalse(open.ok)
        assertNull(open.confirmed)
        assertTrue(open.message, open.message.contains("offen"))
        val confirmed = stop(Box(onCommand = silent, state = { true })).switch(true)
        assertTrue(confirmed.ok)
        val notApplied = stop(Box(onCommand = silent, state = { false })).switch(true)
        assertFalse(notApplied.ok)
        assertTrue(notApplied.message, notApplied.message.contains("nicht aktiv"))
        assertEquals(3, sent.size)
    }

    @Test
    fun warningAboutTheInverterIsNeverHidden() = runTest {
        val answer = ok("neutralize" to jsonOf("ok" to false, "error" to "modbus timeout"))
        val r = stop(Box(onCommand = { answer }, state = { true })).switch(true)
        assertFalse(r.ok)
        assertEquals(true, r.confirmed)
        assertTrue(r.message.contains("modbus timeout"))
    }

    @Test
    fun withoutSessionNothingIsSentAndTheMessageSaysSo() = runTest {
        val r = stop(Box(ready = false, onCommand = { ok() }, state = { null })).switch(true)
        assertFalse(r.ok)
        assertTrue(sent.isEmpty())
        assertFalse("Nichts gesendet, also nichts offen", r.message.contains("offen"))
    }

    @Test
    fun releaseIsConfirmedTheSameWay() = runTest {
        val r = stop(Box(onCommand = { ok() }, state = { false })).switch(false)
        assertTrue(r.ok)
        assertEquals(listOf("/api/control/resume"), sent)
        val denied = LinkResponse(403, jsonOf("error" to "control_not_allowed"))
        assertFalse(stop(Box(onCommand = { denied }, state = { false })).switch(false).ok)
    }
}
