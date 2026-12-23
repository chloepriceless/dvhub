package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.ui.dashboard.plantSentence
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryPeriod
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
import java.time.LocalDate
import java.time.ZoneId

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
        val timeouts = ArrayList<Pair<String, Long>>()
        val acked = ArrayList<String>()
        var items = emptyList<MailboxItem>()
        var closed = false
        var answer: suspend () -> LinkResponse = { LinkResponse(200, jsonOf("ok" to true)) }

        /** Antwort je Pfad (ohne Abfrageteil); sonst gilt `answer`. */
        val answers = HashMap<String, suspend () -> LinkResponse>()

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
            timeouts += path to timeoutMs
            return (answers[path.substringBefore("?")] ?: answer)()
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

    private val start = Instant.parse("2026-12-22T09:00:00Z")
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
        now = { start.plusMillis(testScheduler.currentTime) },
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

    // ── Zusatzdaten für Überblick und Plan ──────────────────────────────────

    private val zone = ZoneId.of("Europe/Berlin")

    private fun status(source: String) = jsonOf(
        "costs" to jsonOf(), "schedule" to jsonOf(
            "rules" to emptyList<Any>(), "active" to jsonOf("gridSetpointW" to jsonOf("value" to -50, "source" to source)),
        ),
    )

    private fun live(setpoint: Int, stop: Boolean = false) =
        LinkEvent.Live(jsonOf("gridSetpointW" to setpoint, "emergencyStop" to stop), "")

    @Test
    fun aNewSetpointBringsItsReasonAtOnce() = runTest {
        var source = "default"
        val conn = FakeConnection(lan).also {
            it.answers["/api/status"] = { LinkResponse(200, status(source)) }
            it.emit(connected())
            it.emit(live(-50))
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        fun reason() = c.state.value.schedule(start.plusMillis(testScheduler.currentTime))["active"]["gridSetpointW"]["source"].string
        assertEquals("default", reason())
        advanceTimeBy(10_000)
        source = "eos_plan"
        conn.emit(live(-50))
        runCurrent()
        assertEquals("unverändert: keine Abfrage", 1, conn.sent.count { it == "GET /api/status" })
        conn.emit(live(4000))
        runCurrent()
        assertEquals("eos_plan", reason())
    }

    @Test
    fun anOldStatusNamesNoCurrentSetpoint() = runTest {
        val conn = FakeConnection(lan).also {
            it.answers["/api/status"] = { LinkResponse(200, status("eos_plan")) }
            it.emit(connected())
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        val later = c.state.value.schedule(start.plusSeconds(200))
        assertEquals("die Regeln bleiben", 0, later["rules"].array?.size)
        assertNull(later["active"]["gridSetpointW"]["source"].string)
    }

    @Test
    fun theSentenceWaitsForThePlanBeforeItNamesAReason() = runTest {
        val conn = FakeConnection(lan).also {
            it.answers["/api/status"] = { LinkResponse(200, status("eos_plan")) }
            it.answers["/api/eos/plan"] = { LinkResponse(200, jsonOf("available" to false)) }
            it.emit(connected())
            it.emit(live(-50))
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        // Sonst stünde beim Öffnen kurz ein anderer Grund und ein anderer nächster Schritt da.
        assertNull(plantSentence(c.state.value, start, zone).reason)
        c.refreshExtras(zone)
        assertEquals("EOS-Plan", plantSentence(c.state.value, start, zone).reason)
    }

    @Test
    fun extrasAreFetchedByAgeAndSurviveAFailure() = runTest {
        val plan = jsonOf("available" to true, "output" to jsonOf("rows" to listOf(jsonOf("ts_utc" to "2026-12-22T09:00:00Z", "socPct" to 50))))
        val conn = FakeConnection(lan).also {
            it.answers["/api/eos/plan"] = { LinkResponse(200, plan) }
            it.answers["/api/ev"] = { LinkResponse(200, jsonOf("vehicle" to jsonOf("socPct" to 61, "connected" to true))) }
            it.answers["/api/history/summary"] =
                { LinkResponse(200, jsonOf("kpis" to jsonOf("pvKwh" to 12.5, "loadKwh" to 8))) }
            it.answers["/api/telemetry/series"] = {
                LinkResponse(200, jsonOf("ok" to true, "data" to listOf(jsonOf("key" to "pv_total_w", "ts" to "2026-12-22T08:00:00Z", "value" to 900))))
            }
            it.emit(connected())
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        c.refreshExtras(zone)
        val extras = c.state.value.extras
        val today = LocalDate.of(2026, 12, 22)
        assertEquals(50.0, extras.plan?.rows?.single()?.socPct)
        assertEquals(61.0, extras.ev?.vehicle?.socPct)
        assertEquals(12.5, extras.pvKwh(start))
        assertNull("nie als Wert von morgen", extras.pvKwh(start.plusSeconds(86_400)))
        assertEquals(900.0, extras.course("pv_total_w", today).single().value, 0.0)
        assertEquals("keine Kurve von gestern", 0, extras.course("pv_total_w", today.plusDays(1)).size)

        conn.sent.clear()
        c.refreshExtras(zone)
        assertEquals("alles noch jung", emptyList<String>(), conn.sent)

        advanceTimeBy(61_000)
        for (path in conn.answers.keys) conn.answers[path] = { throw LinkException.Timeout() }
        c.refreshExtras(zone)
        val kept = c.state.value.extras
        assertEquals("der letzte Plan bleibt", extras.eosPlan, kept.eosPlan)
        assertTrue("mit Hinweis", kept.eosPlanError != null)
        assertEquals(61.0, kept.ev?.vehicle?.socPct)
        advanceTimeBy(300_000)
        c.refreshExtras(zone)
        assertNull("nach fünf Minuten ohne Antwort", c.state.value.extras.ev)
        assertEquals(12.5, c.state.value.extras.pvKwh(start))
    }

    /** Am Zeitpunkt des Abrufs hängt, was der Vergleich als abgeschlossen nimmt. */
    @Test
    fun historyKeepsWhenItWasAsked() = runTest {
        val conn = FakeConnection(lan).also { it.emit(connected()) }
        conn.answers["/api/history/summary"] = { LinkResponse(200, jsonOf("kpis" to jsonOf("pvKwh" to 1.0))) }
        val c = controller { conn }
        c.start()
        runCurrent()
        advanceTimeBy(5_000)
        val answer = c.history(HistoryPeriod.DAY, "2026-12-22", zone) as HistoryAnswer.Ok
        assertEquals(start.plusSeconds(5), answer.summary.loadedAt)
    }

    /** Ohne Verbindung darf die E-Auto-Zeile nicht stundenlang den alten Stand als jetzigen zeigen. */
    @Test
    fun anOldCarStandIsNotShownAsNow() = runTest {
        val conn = FakeConnection(lan).also {
            it.answers["/api/ev"] = { LinkResponse(200, jsonOf("vehicle" to jsonOf("socPct" to 61, "connected" to true))) }
            it.emit(connected())
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        c.refreshExtras(zone, energy = false)
        c.stop()
        assertEquals("kurz bleibt der Stand stehen", 61.0, c.state.value.extras.ev(start.plusSeconds(240))?.vehicle?.socPct)
        assertNull(c.state.value.extras.ev(start.plusSeconds(600)))
    }

    @Test
    fun historyNamesWhatIsMissing() = runTest {
        val conn = FakeConnection(lan).also { it.emit(connected()) }
        val c = controller { conn }
        assertTrue("ohne Verbindung", c.history(HistoryPeriod.DAY, "2026-12-22", zone) is HistoryAnswer.Failed)
        c.start()
        runCurrent()
        conn.answers["/api/history/summary"] = { LinkResponse(403, jsonOf("error" to "pro_required")) }
        assertEquals(HistoryAnswer.ProRequired, c.history(HistoryPeriod.MONTH, "2026-12-22", zone))
        assertTrue("GET /api/history/summary?view=month&date=2026-12-22&lean=1&wait=120" in conn.sent)
        conn.answers["/api/history/summary"] = { LinkResponse(503, jsonOf()) }
        assertEquals(
            HistoryAnswer.Failed("Die Anlage hat keine Messwert-Datenbank."), c.history(HistoryPeriod.DAY, "2026-12-22", zone),
        )
    }

    @Test
    fun marketExtrasKeepTheDayOnErrorsAndDropAWithdrawnForecast() = runTest {
        val conn = FakeConnection(lan).also { it.emit(connected()) }
        val rows = listOf(jsonOf("ts" to "2026-12-22T08:00:00Z", "gridDirectUseKwh" to 0.5))
        val history = LinkResponse(200, jsonOf("ok" to true, "view" to "day", "kpis" to jsonOf("pvKwh" to 1.0), "charts" to jsonOf("dayEnergyLines" to rows)))
        val outlook = LinkResponse(200, jsonOf("ok" to true, "status" to "live", "importSlots" to emptyList<Any>()))
        conn.answers["/api/history/summary"] = { history }
        conn.answers["/api/price/outlook"] = { outlook }
        val c = controller { conn }
        c.start()
        runCurrent()
        c.refreshMarketExtras()
        val at = start
        assertEquals(1, c.state.value.extras.energySlots(at).size)
        assertTrue(c.state.value.extras.importOutlook != null)
        val asked = conn.sent.size
        c.refreshMarketExtras()
        assertEquals("nicht jede Minute neu", asked, conn.sent.size)

        conn.answers["/api/history/summary"] = { throw LinkException.Timeout() }
        conn.answers["/api/price/outlook"] = { throw LinkException.Timeout() }
        c.refreshMarketExtras(force = true)
        assertEquals("ein Aussetzer lässt den Tag stehen", 1, c.state.value.extras.energySlots(at).size)
        assertTrue(c.state.value.extras.energyError != null)
        assertTrue(c.state.value.extras.importOutlook != null)

        conn.answers["/api/history/summary"] = { history }
        conn.answers["/api/price/outlook"] = { LinkResponse(403, jsonOf("ok" to false)) }
        c.refreshMarketExtras(force = true)
        assertNull(c.state.value.extras.energyError)
        assertNull("ohne Freigabe keine Prognose", c.state.value.extras.importOutlook)
        assertTrue("morgen nie die Werte von heute", c.state.value.extras.energySlots(at.plusSeconds(86_400)).isEmpty())
    }

    private val computing = LinkResponse(202, jsonOf("ok" to false, "error" to "computing"))
    private val emptyDay = LinkResponse(200, jsonOf("ok" to true, "view" to "day", "kpis" to jsonOf("pvKwh" to 1.0)))

    private fun TestScope.online(answers: List<LinkResponse>): Pair<SystemController, FakeConnection> {
        val left = answers.toMutableList()
        val conn = FakeConnection(lan).also {
            it.answers["/api/history/summary"] = { if (left.size > 1) left.removeAt(0) else left[0] }
            it.emit(connected())
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        return c to conn
    }

    private fun FakeConnection.historyRequests() = sent.count { it.startsWith("GET /api/history/") }

    @Test
    fun historyWaitsForThePlantOtherRequestsDoNot() = runTest {
        val (c, conn) = online(listOf(emptyDay))
        c.history(HistoryPeriod.DAY, "2026-12-22", zone)
        c.get("/api/status")
        assertEquals(130_000L, conn.timeouts.first { it.first.startsWith("/api/history/") }.second)
        assertEquals(20_000L, conn.timeouts.last { it.first == "/api/status" }.second)
    }

    @Test
    fun resultArrivesAfterThePlantWasStillComputing() = runTest {
        val (c, conn) = online(listOf(computing, computing, emptyDay))
        val started = testScheduler.currentTime
        assertTrue(c.history(HistoryPeriod.DAY, "2026-12-22", zone, repeat = true) is HistoryAnswer.Ok)
        assertEquals(3, conn.historyRequests())
        assertEquals("zweimal zehn Sekunden, weil das 202 sofort kam", 20_000L, testScheduler.currentTime - started)
    }

    @Test
    fun anEndlesslyComputingPlantEndsAfterTenMinutesWithAHint() = runTest {
        val (c, _) = online(listOf(computing))
        val started = testScheduler.currentTime
        assertEquals(
            HistoryAnswer.Failed("Die Anlage rechnet noch. Bitte später noch einmal öffnen."),
            c.history(HistoryPeriod.YEAR, "2026-12-22", zone, repeat = true),
        )
        assertEquals(600_000L, testScheduler.currentTime - started)
    }

    @Test
    fun aCancelledHistoryAsksNoMore() = runTest {
        val (c, conn) = online(listOf(computing))
        val loading = async { c.history(HistoryPeriod.YEAR, "2026-12-22", zone, repeat = true) }
        runCurrent()
        loading.cancel()
        advanceTimeBy(60_000)
        assertEquals(1, conn.historyRequests())
    }

    @Test
    fun anOlderPlantIsAskedOnceAndTheMessageIsUnderstandable() = runTest {
        val (c, conn) = online(listOf(LinkResponse(502, jsonOf("error" to "loopback_timeout"))))
        assertEquals(
            HistoryAnswer.Failed(
                "Die Anlage braucht für diese Auswertung länger, als die Verbindung wartet. " +
                    "Mit einem neueren DVhub-Stand klappt es.",
            ),
            c.history(HistoryPeriod.YEAR, "2026-12-22", zone, repeat = true),
        )
        assertEquals(1, conn.historyRequests())
    }

    /** Markt, Überblick und Details fragen einmal; sie dürfen an einer rechnenden Anlage nicht hängen. */
    @Test
    fun marketDoesNotRepeatWhileThePlantIsComputing() = runTest {
        val (c, conn) = online(listOf(computing))
        c.refreshMarketExtras()
        assertEquals(1, conn.historyRequests())
        assertEquals("Die Anlage rechnet noch. Bitte später noch einmal öffnen.", c.state.value.extras.energyError)
    }

    @Test
    fun aSlowHistoryHoldsNothingElseUp() = runTest {
        val outlook = LinkResponse(200, jsonOf("ok" to true, "status" to "live", "importSlots" to emptyList<Any>()))
        val slow = CompletableDeferred<LinkResponse>()
        val conn = FakeConnection(lan).also {
            it.answers["/api/eos/plan"] = { LinkResponse(200, jsonOf("available" to false)) }
            it.answers["/api/history/summary"] = { slow.await() }
            it.answers["/api/price/outlook"] = { outlook }
            it.emit(connected())
        }
        val c = controller { conn }
        c.start()
        runCurrent()
        val extras = async { c.refreshExtras(zone) }
        runCurrent()
        assertTrue("EOS-Plan steht, bevor die Historie da ist", c.state.value.extras.eosPlan != null)
        val market = async { c.refreshMarketExtras() }
        runCurrent()
        assertTrue("die Prognose wartet nicht auf die Historie", c.state.value.extras.importOutlook != null)
        slow.complete(emptyDay)
        extras.await()
        market.await()
        assertEquals(1.0, c.state.value.extras.pvKwh(start))
        assertTrue("die Energie überschreibt nichts anderes", c.state.value.extras.importOutlook != null)
        assertTrue(c.state.value.extras.eosPlan != null)
    }
}
