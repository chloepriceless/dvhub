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
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.receiveAsFlow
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
import java.time.Instant

@OptIn(ExperimentalCoroutinesApi::class)
class SystemControllerTest {
    private val lan = LinkRoute("ws://192.168.1.5/api/mobile-link/ws", LinkRoute.Kind.LAN)
    private val relay = LinkRoute("wss://relay.invalid/v1/ws", LinkRoute.Kind.RELAY)

    private val credentials = LinkCredentials(
        "pub", "box", "Anlage", "dev", "Handy", listOf("read", "control"),
        jsonOf("v" to 1), "key", relay.url, listOf(lan.url), "ref",
    )

    private class FakeConnection(override val route: LinkRoute, val ready: Boolean = true) : PlantConnection {
        private val sink = Channel<LinkEvent>(Channel.UNLIMITED)
        override val events = sink.receiveAsFlow()
        val sent = ArrayList<String>()
        val acked = ArrayList<String>()
        var items = emptyList<MailboxItem>()
        var closed = false
        var answer: suspend () -> LinkResponse = { LinkResponse(200, jsonOf("ok" to true)) }

        fun emit(e: LinkEvent) = sink.trySend(e)
        override suspend fun isSessionReady() = ready && !closed
        override suspend fun subscribe(live: Boolean, intervalMs: Int) = Unit
        override suspend fun fetchMailbox(timeoutMs: Long) = items
        override suspend fun ackMailbox(ids: List<String>) { acked += ids }
        override suspend fun request(
            method: String, path: String, body: JsonElement?, timeoutMs: Long, gate: SendGate?,
        ): LinkResponse {
            if (closed) throw LinkException.BoxOffline()
            if (gate != null && !gate.pass()) throw LinkException.NotSent()
            sent += "$method $path"
            return answer()
        }
        override suspend fun close() {
            closed = true
            sink.close()
        }
    }

    private class Storage : MailboxStorage {
        var saved: MailboxState? = null
        var works = true
        override fun load(boxId: String) = MailboxState()
        override fun save(boxId: String, state: MailboxState): Boolean {
            if (works) saved = state
            return works
        }
    }

    private val storage = Storage()
    private val stored = ArrayList<LinkCredentials>()

    private fun TestScope.controller(connect: suspend (LinkRoute) -> PlantConnection) = SystemController(
        credentials,
        object : PlantDialer {
            override val confirmsOnDevice = true
            override fun routes(credentials: LinkCredentials) = listOf(lan, relay)
            override fun prepare(credentials: LinkCredentials) = Connect { connect(it) }
        },
        storage, backgroundScope, { testScheduler.currentTime }, renew = { _, new -> new.also { stored += it } },
    )

    private fun connected(vararg f: Pair<String, Any?>) = LinkEvent.Connected(jsonOf("t" to "welcome", *f))

    @Test
    fun fallsBackToRelayAndAdoptsWelcome() = runTest {
        val conn = FakeConnection(relay).also { it.emit(connected("perms" to listOf("read"), "ticket" to jsonOf("v" to 2))) }
        val c = controller { if (it == lan) throw LinkException.Timeout() else conn }
        c.start()
        runCurrent()
        assertEquals(Connection.Online(LinkRoute.Kind.RELAY), c.state.value.connection)
        assertFalse("Herabstufung übernommen", c.state.value.canControl)
        assertEquals(listOf("read"), stored.single().perms)
    }

    @Test
    fun unpairedDeviceStopsTryingOtherRoutesAndOffersRepair() = runTest {
        val tried = ArrayList<LinkRoute>()
        val c = controller {
            tried += it
            throw LinkException.Closed(4003, "device_not_allowed")
        }
        c.start()
        runCurrent()
        assertEquals(listOf(lan), tried)
        assertTrue((c.state.value.connection as Connection.Offline).repair)
    }

    @Test
    fun commandWithoutAnswerIsUnknownAndNeverRepeatedAfterReconnect() = runTest {
        val opened = ArrayList<FakeConnection>()
        val c = controller {
            FakeConnection(lan).also { conn ->
                conn.answer = { throw LinkException.Closed(1006, "") }
                conn.emit(connected())
                opened += conn
            }
        }
        c.start()
        runCurrent()
        val result = runCatching { c.send("POST", "/api/control/stop", jsonOf()) }
        assertTrue(result.exceptionOrNull() is OutcomeUnknownException)
        opened.first().emit(LinkEvent.Closed(LinkException.Closed(1006, "")))
        opened.first().close()
        advanceTimeBy(60_000)
        runCurrent()
        assertTrue("neu verbunden", opened.size >= 2)
        assertEquals(listOf("POST /api/control/stop"), opened.flatMap { it.sent }.filter { it.startsWith("POST") })
    }

    /** Der ganze Ablauf: Befehl ohne Antwort, Verbindung getrennt, Zustand auf der neuen gelesen. */
    @Test
    fun silentCommandIsFollowedByAReadOnANewConnection() = runTest {
        for (activate in listOf(true, false)) {
            val opened = ArrayList<FakeConnection>()
            val c = controller {
                FakeConnection(lan).also { conn ->
                    val first = opened.isEmpty()
                    conn.answer = {
                        when {
                            !first -> LinkResponse(200, jsonOf("emergencyStop" to jsonOf("active" to activate)))
                            conn.sent.last().startsWith("POST") -> {
                                conn.emit(LinkEvent.Closed(LinkException.Timeout()))
                                conn.close()
                                throw LinkException.Timeout()
                            }
                            else -> throw LinkException.Timeout()
                        }
                    }
                    conn.emit(connected())
                    opened += conn
                }
            }
            c.start()
            runCurrent()
            c.emergencyStop.start(activate)
            advanceTimeBy(30_000)
            runCurrent()
            val result = c.emergencyStop.operation.value.result!!
            assertEquals(Delivery.NO_ANSWER, result.delivery)
            assertEquals(activate, result.confirmed)
            assertEquals(2, opened.size)
            assertEquals("genau ein Befehl", 1, opened.flatMap { it.sent }.count { it.startsWith("POST") })
            assertTrue("auf der alten danach nichts mehr", opened[0].sent.last().startsWith("POST"))
            assertTrue(opened[1].sent.contains("GET /api/status"))
            c.stop()
            runCurrent()
        }
    }

    @Test
    fun commandIsNotSentWhenTheBoxIsOffline() = runTest {
        val conn = FakeConnection(relay, ready = false)
        val c = controller { conn }
        c.start()
        runCurrent()
        assertEquals(Connection.BoxOffline(LinkRoute.Kind.RELAY), c.state.value.connection)
        val result = runCatching { c.send("POST", "/api/control/stop", jsonOf()) }
        assertTrue(result.exceptionOrNull() is LinkException.BoxOffline)
        assertTrue(conn.sent.isEmpty())
    }

    @Test
    fun mailboxIsAcknowledgedOnlyAfterSaving() = runTest {
        val event = jsonOf("t" to "event", "ts" to "2026-11-29T10:00:00Z", "alarmsActive" to 1)
        for (works in listOf(false, true)) {
            storage.works = works
            val conn = FakeConnection(relay, ready = false)
            conn.items = listOf(MailboxItem("1", null, Instant.EPOCH, event))
            val c = controller { conn }
            c.start()
            runCurrent()
            assertEquals(1, c.state.value.mailbox.events.size)
            assertEquals(if (works) listOf("1") else emptyList<String>(), conn.acked)
            c.stop()
            runCurrent()
        }
    }

    /** Codex db192c63: Nach einem misslungenen Speichern wurde beim zweiten Abholen trotzdem quittiert. */
    @Test
    fun eventsAreNotAcknowledgedOnASecondFetchWhileSavingStillFails() = runTest {
        storage.works = false
        val event = jsonOf("t" to "event", "ts" to "2026-11-29T10:00:00Z", "alarmsActive" to 1)
        val conn = FakeConnection(relay, ready = false)
        conn.items = listOf(MailboxItem("1", null, Instant.EPOCH, event))
        val c = controller { conn }
        c.start()
        runCurrent()
        conn.emit(LinkEvent.BoxOffline)
        runCurrent()
        assertTrue("nie gespeichert, also nie quittiert", conn.acked.isEmpty())
        storage.works = true
        conn.emit(LinkEvent.BoxOffline)
        runCurrent()
        assertEquals(listOf("1"), conn.acked)
        assertEquals(1, storage.saved?.events?.size)
    }

    @Test
    fun homeNetworkTakesOverButNotDuringARequest() = runTest {
        var lanWorks = false
        val viaRelay = FakeConnection(relay).also { it.emit(connected()) }
        val viaLan = ArrayList<FakeConnection>()
        val c = controller {
            when {
                it == relay -> viaRelay
                lanWorks -> FakeConnection(lan).also { l -> l.emit(connected()); viaLan += l }
                else -> throw LinkException.Timeout()
            }
        }
        c.start()
        runCurrent()
        lanWorks = true
        val answer = CompletableDeferred<LinkResponse>()
        viaRelay.answer = { answer.await() }
        val pending = async { c.send("POST", "/api/control/stop", jsonOf()) }
        advanceTimeBy(31_000)
        runCurrent()
        assertFalse("Umschalten hätte die Anfrage abgebrochen", viaRelay.closed)
        assertTrue("Probeverbindung geschlossen", viaLan.single().closed)
        answer.complete(LinkResponse(200, jsonOf("ok" to true)))
        assertEquals(200, pending.await().status)
        advanceTimeBy(31_000)
        runCurrent()
        assertTrue(viaRelay.closed)
        assertEquals(Connection.Online(LinkRoute.Kind.LAN), c.state.value.connection)
        assertFalse(viaLan.last().closed)
    }

    @Test
    fun stopClosesTheConnectionAndRestartWorks() = runTest {
        val opened = ArrayList<FakeConnection>()
        val c = controller { FakeConnection(lan).also { conn -> conn.emit(connected()); opened += conn } }
        c.start()
        c.start()
        runCurrent()
        assertEquals(1, opened.size)
        c.stop()
        c.start()
        runCurrent()
        assertTrue(opened.first().closed)
        assertEquals(2, opened.size)
        assertTrue(c.state.value.isOnline)
    }

    /** So antwortet eine Box ohne Zählerwerte: `day` null, Beträge 0. */
    @Test
    fun unmeasuredZeroOfTheBoxIsNotShownAsZero() = runTest {
        val conn = FakeConnection(lan).also { it.emit(connected()) }
        val now = Instant.parse("2026-11-29T13:00:00Z")
        fun status(day: String?) = LinkResponse(
            200, jsonOf("costs" to jsonOf("day" to day, "netEur" to 0, "costEur" to 0, "importKwh" to 0)),
        )
        conn.answer = { status(null) }
        val c = controller { conn }
        c.start()
        runCurrent()
        assertNull(c.state.value.detail!!.today(now).netEur)
        conn.answer = { status("2026-11-28") }
        advanceTimeBy(61_000)
        runCurrent()
        assertNull("Wert von gestern", c.state.value.detail!!.today(now).costEur)
        conn.answer = { status("2026-11-29") }
        advanceTimeBy(61_000)
        runCurrent()
        assertEquals("gemessene 0 bleibt 0", 0.0, c.state.value.detail!!.today(now).costEur)
        c.stop()
        runCurrent()
        val reads = conn.sent.size
        advanceTimeBy(300_000)
        assertEquals("nach dem Trennen keine Abfragen", reads, conn.sent.size)
    }

    @Test
    fun olderMailboxNeverReplacesNewerLiveValue() = runTest {
        val conn = FakeConnection(lan).also { it.emit(connected()) }
        conn.items = listOf(
            MailboxItem(
                "latest", "latest", Instant.EPOCH,
                jsonOf("ts" to "2026-11-29T09:00:00Z", "status" to jsonOf("soc" to 10)),
            ),
        )
        val c = controller { conn }
        c.start()
        runCurrent()
        assertEquals(10.0, c.state.value.displayStatus?.soc)
        conn.emit(LinkEvent.Live(jsonOf("soc" to 55), "2026-11-29T10:00:00Z"))
        runCurrent()
        assertEquals(55.0, c.state.value.displayStatus?.soc)
        assertEquals(Instant.parse("2026-11-29T10:00:00Z"), c.state.value.displayAt)
        assertNull(c.state.value.displayStatus?.loadW)
    }
}
