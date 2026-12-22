package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.shared.CredentialRepository
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import capital.bikinibottom.dvhub.shared.SealedStorage
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.Job
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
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
class AppModelTest {
    private fun plant(id: String, key: String? = "key.$id") = LinkCredentials(
        "pub", id, "Anlage $id", "dev", "Handy", listOf("read"), jsonOf("v" to 1), "mk", null, emptyList(), key,
    )

    private class Storage(var result: Loaded) : SealedStorage {
        var works = true
        val saves = ArrayList<List<LinkCredentials>>()
        var resets = 0
        override fun load() = result
        override fun save(list: List<LinkCredentials>): Boolean {
            if (works) {
                saves += list
                result = Loaded.Systems(list)
            }
            return works
        }
        override fun reset() {
            resets++
            result = Loaded.Systems(emptyList())
        }
    }

    private class Prefs : Preferences {
        override var selectedId: String? = null
        val forgotten = ArrayList<String>()
        val shown = ArrayList<String>()
        var cleared = 0
        override fun load(boxId: String) = MailboxState()
        override fun save(boxId: String, state: MailboxState) = true
        override fun forget(boxId: String) { forgotten += boxId }
        override fun saveStatus(boxId: String, boxName: String, status: LiveStatus, at: Instant) { shown += boxId }
        override fun clearSnapshot() { cleared++ }
    }

    private val commands = ArrayList<String>()
    private var connectAfterMs = 0L
    private var answerAfterMs = 0L

    /** Antwort auf Befehle; null: Die Anlage meldet sich ab. */
    private var answer: LinkResponse? = null

    /** Not-Halt je Anlage, wie ihn `/api/status` meldet. */
    private val plantStops = HashMap<String, Boolean>()
    private val held = ArrayList<Job>()
    private var clock = { 0L }

    /** Zeit im Ruhezustand: `elapsed` läuft weiter, Timer nicht. */
    private var sleepMs = 0L
    private var mostOpen = 0

    private inner class Conn(val id: String) : PlantConnection {
        private val sink = Channel<LinkEvent>(Channel.UNLIMITED)
        var closed = false
        val openedAt = clock()
        var closedAt = -1L
        val reads = ArrayList<String>()
        var quietAt = -1L
        override suspend fun onlyAwaitAnswers() { quietAt = clock() }
        private val gone = CompletableDeferred<Unit>()
        override val events = sink.receiveAsFlow()
        override val route = LinkRoute("demo://x", LinkRoute.Kind.DEMO)
        fun emit(e: LinkEvent) = sink.trySend(e)
        override suspend fun isSessionReady() = !closed
        override suspend fun subscribe(live: Boolean, intervalMs: Int) = Unit
        override suspend fun fetchMailbox(timeoutMs: Long) = emptyList<MailboxItem>()
        override suspend fun ackMailbox(ids: List<String>) = Unit
        override suspend fun request(
            method: String, path: String, body: JsonElement?, timeoutMs: Long, gate: SendGate?,
        ): LinkResponse {
            if (closed) throw LinkException.BoxOffline()
            if (gate != null && !gate.pass()) throw LinkException.NotSent()
            if (method == "GET") {
                reads += path
                val active = plantStops[id] ?: throw LinkException.BoxOffline()
                return LinkResponse(200, jsonOf("emergencyStop" to jsonOf("active" to active)))
            }
            commands += "$id $path"
            // Wie bei der echten Verbindung endet eine offene Anfrage mit ihr. Eine spätere Antwort zählt nicht.
            if (withTimeoutOrNull(answerAfterMs) { gone.await() } != null) throw LinkException.Closed(1006, "")
            return answer ?: throw LinkException.BoxOffline()
        }
        override suspend fun close() {
            if (!closed) closedAt = clock()
            closed = true
            gone.complete(Unit)
            sink.close()
        }
    }

    private val opened = ArrayList<Conn>()
    private val open get() = opened.filter { !it.closed }.map { it.id }

    private val dialer = object : PlantDialer {
        override val confirmsOnDevice = true
        override fun routes(credentials: LinkCredentials) = listOf(LinkRoute("ws://x", LinkRoute.Kind.LAN))
        override fun prepare(credentials: LinkCredentials) = Connect {
            delay(connectAfterMs)
            Conn(credentials.id).also { c ->
                c.emit(LinkEvent.Connected(jsonOf("t" to "welcome")))
                opened += c
                mostOpen = maxOf(mostOpen, open.size)
            }
        }
    }

    private inner class Demo(override var isActive: Boolean = false) : DemoPlantAccess {
        override val credentials = plant("demo", key = null)
        override val dialer = this@AppModelTest.dialer
        override fun start() { isActive = true }
        override fun end() { isActive = false }
    }

    private val prefs = Prefs()
    private val deletedKeys = ArrayList<String>()

    private fun TestScope.model(
        storage: Storage,
        demo: Demo = Demo(),
        repository: CredentialRepository = CredentialRepository(storage),
        scope: CoroutineScope = backgroundScope,
    ) = AppModel(
        repository, prefs, demo, { deletedKeys += it }, dialer, scope,
        elapsed = { testScheduler.currentTime + sleepMs }, holdProcess = { held += it },
    ).also { clock = { testScheduler.currentTime } }

    @Test
    fun onlyTheRememberedPlantConnectsAndOnlyInTheForeground() = runTest {
        prefs.selectedId = "b"
        val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
        m.activate()
        runCurrent()
        assertEquals(listOf("b"), open)
        m.select("a")
        runCurrent()
        assertEquals(listOf("a"), open)
        assertEquals(1, prefs.cleared)
        m.deactivate()
        runCurrent()
        assertTrue(open.isEmpty())
        m.select("b")
        advanceTimeBy(60_000)
        assertTrue("Im Hintergrund wird nicht verbunden", open.isEmpty())
    }

    @Test
    fun lockedDeviceNeverOverwritesAndRecoversByItself() = runTest {
        prefs.selectedId = "a"
        val storage = Storage(Loaded.Locked)
        val m = model(storage)
        m.activate()
        assertEquals(StorageState.LOCKED, m.state.value.storage)
        assertFalse(m.adopt(plant("neu")))
        assertFalse(m.remove("a"))
        m.resetDamagedStorage()
        assertTrue(storage.saves.isEmpty())
        assertEquals(0, storage.resets)
        assertEquals("a", prefs.selectedId)
        storage.result = Loaded.Systems(listOf(plant("a")))
        m.activate()
        runCurrent()
        assertEquals(StorageState.OK, m.state.value.storage)
        assertEquals(listOf("a"), open)
    }

    @Test
    fun damagedStorageIsOnlyResetOnRequest() = runTest {
        val storage = Storage(Loaded.Damaged)
        val m = model(storage)
        m.activate()
        m.activate()
        assertEquals(StorageState.DAMAGED, m.state.value.storage)
        assertEquals(0, storage.resets)
        assertFalse(m.adopt(plant("neu")))
        m.resetDamagedStorage()
        assertEquals(1, storage.resets)
        assertTrue(m.adopt(plant("neu")))
        assertEquals("neu", m.state.value.selectedId)
    }

    @Test
    fun demoSilencesRealPlantsAndLeavesNoTrace() = runTest {
        val storage = Storage(Loaded.Systems(listOf(plant("a"))))
        val m = model(storage)
        m.activate()
        runCurrent()
        m.startDemo()
        advanceTimeBy(120_000)
        runCurrent()
        assertEquals(listOf("demo"), open)
        assertTrue(m.state.value.demoSelected)
        m.endDemo()
        runCurrent()
        assertEquals(listOf("a"), open)
        assertEquals(listOf("demo"), prefs.forgotten)
        assertTrue("Die Demo speichert keine Zugangsdaten", storage.saves.isEmpty())
        assertNull(m.state.value.demo)
    }

    @Test
    fun selectedDemoWorksWhileRealPlantsAreUnreadable() = runTest {
        prefs.selectedId = "demo"
        val m = model(Storage(Loaded.Locked), Demo(isActive = true))
        m.activate()
        runCurrent()
        assertEquals(listOf("demo"), open)
        assertEquals(StorageState.LOCKED, m.state.value.storage)
    }

    @Test
    fun failedSaveKeepsTheOldPairingAndItsKey() = runTest {
        val storage = Storage(Loaded.Systems(listOf(plant("a"))))
        val m = model(storage)
        m.activate()
        storage.works = false
        assertFalse(m.adopt(plant("a", key = "neu")))
        assertTrue(deletedKeys.isEmpty())
        assertEquals("key.a", m.state.value.systems.single().keyRef)
        assertFalse(m.remove("a"))
        storage.works = true
        assertTrue(m.adopt(plant("a", key = "neu")))
        assertEquals(listOf("key.a"), deletedKeys)
        assertEquals("neu", storage.saves.single().single().keyRef)
    }

    @Test
    fun renewalIsRetriedWithTheNextWelcomeAfterTheDeviceWasLocked() = runTest {
        val storage = Storage(Loaded.Systems(listOf(plant("a"))))
        val m = model(storage)
        storage.works = false
        m.activate()
        runCurrent()
        val welcome = LinkEvent.Connected(jsonOf("perms" to emptyList<String>(), "box" to jsonOf("name" to "Neu")))
        opened.single().emit(welcome)
        runCurrent()
        assertEquals("Anlage a", m.state.value.systems.single().boxName)
        assertEquals("Rechte gelten sofort", emptyList<String>(), m.selected!!.state.value.sessionPerms)
        storage.works = true
        opened.single().emit(welcome)
        runCurrent()
        assertEquals("Neu", storage.saves.single().single().boxName)
        assertEquals("Neu", m.state.value.systems.single().boxName)
    }

    @Test
    fun renewalFromTheBackgroundReachesTheAppAndTheNextOneStillFits() = runTest {
        val storage = Storage(Loaded.Systems(listOf(plant("a"))))
        val repository = CredentialRepository(storage)
        val m = model(storage, repository = repository)
        m.activate()
        runCurrent()
        val before = storage.load().let { (it as Loaded.Systems).list.single() }
        assertEquals(
            CredentialRepository.Renewal.SAVED,
            repository.renew(before, before.copy(relay = "wss://neu.invalid/v1/ws")),
        )
        runCurrent()
        assertEquals("wss://neu.invalid/v1/ws", m.selected!!.state.value.credentials.relay)
        opened.single().emit(LinkEvent.Connected(jsonOf("box" to jsonOf("name" to "Neu"))))
        runCurrent()
        val stored = (storage.load() as Loaded.Systems).list.single()
        assertEquals("Neu", stored.boxName)
        assertEquals("wss://neu.invalid/v1/ws", stored.relay)
    }

    /**
     * Der bestätigte Befehl wartet noch auf die Verbindung. Wechselt man die Anlage, geht man in
     * den Hintergrund oder entfernt sie, darf er nie mehr hinausgehen, auch nicht nach der
     * Rückkehr. Für das Aufheben gilt dasselbe. Alle Fälle werden gesammelt, damit jeder einzeln
     * auffällt.
     */
    @Test
    fun waitingCommandIsDroppedWhenThePlantOrTheAppIsLeft() = runTest {
        val leave = listOf<Pair<String, AppModel.() -> Unit>>(
            "andere Anlage und zurück" to { select("b"); select("a") },
            "Hintergrund und zurück" to { deactivate(); activate() },
            "Demo und zurück" to { startDemo(); endDemo() },
            "neu gekoppelt" to { adopt(plant("a", key = "neu")) },
            "entfernt" to { remove("a") },
            "Demo beendet" to { endDemo(); startDemo() },
        )
        val late = ArrayList<String>()
        for ((name, action) in leave) for (activate in listOf(true, false)) {
            commands.clear()
            prefs.selectedId = "a"
            connectAfterMs = 2_000
            val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
            m.activate()
            if (name == "Demo beendet") m.startDemo()
            runCurrent()
            val stop = m.selected!!.emergencyStop
            stop.start(activate)
            advanceTimeBy(500)
            m.action()
            advanceTimeBy(120_000)
            runCurrent()
            if (commands.isNotEmpty()) late += "$name, auslösen=$activate: $commands"
            val operation = stop.operation.value
            if (operation.running) late += "$name, auslösen=$activate: läuft noch"
            if (operation.result?.delivery != Delivery.NOT_SENT) late += "$name, auslösen=$activate: $operation"
            m.deactivate()
            runCurrent()
        }
        assertEquals("", late.joinToString("\n"))
    }

    /** Die Antwort auf einen übergebenen Befehl ändert nur ihren eigenen Versuch, nie eine andere Anlage. */
    @Test
    fun aLateAnswerOnlyTouchesItsOwnPlant() = runTest {
        for (activate in listOf(true, false)) {
            commands.clear()
            opened.clear()
            answerAfterMs = 5_000
            prefs.selectedId = "a"
            val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
            m.activate()
            runCurrent()
            val old = m.selected!!.emergencyStop
            old.start(activate)
            advanceTimeBy(1_000)
            m.select("b")
            val other = m.selected!!.emergencyStop
            // Auch die neu gekoppelte Anlage mit derselben Kennung ist eine andere.
            m.adopt(plant("a", key = "neu"))
            val again = m.selected!!.emergencyStop
            advanceTimeBy(60_000)
            runCurrent()
            assertEquals(1, commands.size)
            assertEquals(Delivery.NO_ANSWER, old.operation.value.result?.delivery)
            assertEquals(listOf(StopOperation(), StopOperation()), listOf(other, again).map { it.operation.value })
            m.deactivate()
            runCurrent()
        }
    }

    private val accepted = LinkResponse(200, jsonOf("ok" to true))

    /**
     * Auslösen: Ein übergebener Not-Halt hat ab der Übergabe höchstens 5 s für die Antwort, auch
     * wenn man die Anlage oder die App verlässt. Aufheben: sofort trennen. Nie ein zweites Mal senden.
     * Die Verbindung ist dabei still und meldet von sich aus nie ein Ende. Die Frist braucht also
     * weder Pings noch ein Ereignis der Verbindung.
     */
    @Test
    fun onlyAHandedOverStopGetsFiveSecondsForItsAnswer() = runTest {
        answer = accepted
        val leave = listOf<Pair<String, AppModel.() -> Unit>>(
            "andere Anlage" to { select("b") },
            "Hintergrund" to { deactivate() },
        )
        val expected = ArrayList<String>()
        val seen = ArrayList<String>()
        for ((name, action) in leave) for (activate in listOf(true, false)) {
            // Verlassen nach, Antwort nach, erwartet: getrennt nach, Ergebnis
            for ((leaveAt, answerAt, stopResult) in listOf(
                Triple(1_000L, 4_900L, 4_900L to Delivery.ANSWERED),
                Triple(1_000L, 5_100L, 5_000L to Delivery.NO_ANSWER),
                Triple(4_999L, 5_100L, 5_000L to Delivery.NO_ANSWER),
                Triple(5_001L, 8_000L, 5_001L to Delivery.NO_ANSWER),
            )) {
                commands.clear()
                opened.clear()
                held.clear()
                answerAfterMs = answerAt
                prefs.selectedId = "a"
                val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
                m.activate()
                runCurrent()
                val old = m.selected!!.emergencyStop
                val sentAt = testScheduler.currentTime
                old.start(activate)
                advanceTimeBy(leaveAt)
                runCurrent()
                m.action()
                runCurrent()
                // Der Abbau ist schon abgebrochen, aber noch nicht fertig: Nur darauf kommt es an.
                val waits = held.count { !it.isCompleted }
                advanceTimeBy(90_000)
                runCurrent()
                val label = "$name, auslösen=$activate, verlassen $leaveAt, Antwort $answerAt"
                val (closedAt, delivery) = if (activate) stopResult else leaveAt to Delivery.NO_ANSWER
                expected += "$label: getrennt $closedAt $delivery, gehalten ${if (closedAt > leaveAt) 1 else 0}, " +
                    "1 Befehl, still ab ${if (closedAt > leaveAt) leaveAt else -1}"
                seen += "$label: getrennt ${opened.first().closedAt - sentAt} ${old.operation.value.result?.delivery}, " +
                    "gehalten $waits, ${commands.size} Befehl, " +
                    "still ab ${opened.first().quietAt.let { if (it < 0) -1 else it - sentAt }}"
                assertTrue("Prozess nicht länger gehalten", held.all { it.isCompleted })
                m.deactivate()
                runCurrent()
            }
        }
        assertEquals(expected.joinToString("\n"), seen.joinToString("\n"))
    }

    /** Verlässt eine Anlage endgültig, 1 s nach der Übergabe, und prüft, was davon übrig bleibt. */
    private fun TestScope.leaveForGood(activate: Boolean, action: AppModel.() -> Unit): String {
        commands.clear()
        opened.clear()
        deletedKeys.clear()
        mostOpen = 0
        plantStops.clear()
        plantStops["a"] = !activate
        answerAfterMs = 300_000
        prefs.selectedId = "a"
        val storage = Storage(Loaded.Systems(listOf(plant("a"))))
        val m = model(storage)
        m.activate()
        runCurrent()
        val old = m.selected!!.emergencyStop
        val sentAt = testScheduler.currentTime
        old.start(activate)
        advanceTimeBy(1_000)
        runCurrent()
        val first = opened.single()
        val readsBefore = first.reads.size
        m.action()
        // Sofort, unabhängig von der Verbindung.
        val stored = (storage.result as Loaded.Systems).list.map { it.keyRef }
        val gone = "gespeichert=$stored gelöscht=$deletedKeys"
        runCurrent()
        val quiet = if (first.quietAt < 0) -1 else first.quietAt - sentAt
        advanceTimeBy(60_000)
        runCurrent()
        val shown = m.selected?.emergencyStop?.operation?.value
        val second = opened.getOrNull(1)
        val order = second?.let { if (first.closedAt <= it.openedAt) "danach verbunden" else "zu früh verbunden" }
        val result = "$gone, still=$quiet, zu=${first.closedAt - sentAt}, $order, gleichzeitig=$mostOpen, " +
            "nachgelesen=${first.reads.size - readsBefore}, ${old.operation.value.result?.delivery} " +
            "bestätigt=${old.operation.value.result?.confirmed}, neue Anzeige=${shown == null || shown == StopOperation()}, " +
            "Befehle=${commands.size}"
        m.deactivate()
        runCurrent()
        return result
    }

    @Test
    fun removingThePlantKeepsOnlyTheWaitForTheAnswer() = runTest {
        val seen = listOf(true, false).map { "auslösen=$it: " + leaveForGood(it) { remove("a") } }
        val expected = listOf(true, false).map {
            "auslösen=$it: gespeichert=[] gelöscht=[key.a], still=${if (it) 1000 else -1}, zu=${if (it) 5000 else 1000}, " +
                "null, gleichzeitig=1, nachgelesen=0, NO_ANSWER bestätigt=null, neue Anzeige=true, Befehle=1"
        }
        assertEquals(expected.joinToString("\n"), seen.joinToString("\n"))
    }

    @Test
    fun repairedPlantConnectsOnlyAfterTheOldConnectionIsClosed() = runTest {
        val ways = listOf<Pair<String, AppModel.() -> Unit>>(
            "neu gekoppelt" to { adopt(plant("a", key = "neu")) },
            "entfernt und gekoppelt" to { remove("a"); adopt(plant("a", key = "neu")) },
        )
        val seen = ArrayList<String>()
        val expected = ArrayList<String>()
        for ((name, way) in ways) for (activate in listOf(true, false)) {
            seen += "$name, auslösen=$activate: " + leaveForGood(activate, way)
            expected += "$name, auslösen=$activate: gespeichert=[neu] gelöscht=[key.a], " +
                "still=${if (activate) 1000 else -1}, zu=${if (activate) 5000 else 1000}, danach verbunden, " +
                "gleichzeitig=1, nachgelesen=0, NO_ANSWER bestätigt=null, neue Anzeige=true, Befehle=1"
        }
        assertEquals(expected.joinToString("\n"), seen.joinToString("\n"))
    }

    /** Nichts darf eine entfernte Anlage mit ihren Zugangsdaten im Speicher halten. */
    @Test
    fun nothingKeepsRunningForARemovedPlant() = runTest {
        val running = ArrayList<String>()
        for (activate in listOf(true, false)) {
            answerAfterMs = 300_000
            prefs.selectedId = "a"
            val parent = Job(backgroundScope.coroutineContext[Job])
            val scope = CoroutineScope(backgroundScope.coroutineContext + parent)
            val m = model(Storage(Loaded.Systems(listOf(plant("a")))), scope = scope)
            runCurrent()
            val idle = parent.children.count { it.isActive }
            m.activate()
            runCurrent()
            m.selected!!.emergencyStop.start(activate)
            advanceTimeBy(1_000)
            m.remove("a")
            advanceTimeBy(30_000)
            runCurrent()
            val left = parent.children.count { it.isActive } - idle
            if (left != 0) running += "auslösen=$activate: $left"
            parent.cancel()
        }
        assertEquals(emptyList<String>(), running)
    }

    /** Im Ruhezustand laufen keine Timer. Beim Aufwachen ist die Frist trotzdem um. */
    @Test
    fun sleepDoesNotExtendTheFiveSeconds() = runTest {
        answerAfterMs = 300_000
        prefs.selectedId = "a"
        val m = model(Storage(Loaded.Systems(listOf(plant("a")))))
        m.activate()
        runCurrent()
        m.selected!!.emergencyStop.start(true)
        advanceTimeBy(1_000)
        m.deactivate()
        runCurrent()
        assertFalse("die Frist läuft", opened.single().closed)
        sleepMs = 60_000
        advanceTimeBy(1_000)
        assertTrue("nach dem Aufwachen getrennt", opened.single().closed)
    }

    /** Wer während der Frist hin und her wechselt, bekommt nie zwei Verbindungen zu einer Anlage. */
    @Test
    fun comingBackDuringTheFiveSecondsReadsOnOneNewConnection() = runTest {
        answerAfterMs = 300_000
        plantStops["a"] = true
        prefs.selectedId = "a"
        val m = model(Storage(Loaded.Systems(listOf(plant("a")))))
        m.activate()
        runCurrent()
        val stop = m.selected!!.emergencyStop
        stop.start(true)
        repeat(3) {
            advanceTimeBy(500)
            m.deactivate()
            advanceTimeBy(500)
            m.activate()
        }
        advanceTimeBy(1_900)
        assertEquals("noch die erste Verbindung", 1, opened.size)
        advanceTimeBy(20_000)
        assertEquals(listOf("a"), open)
        assertEquals("nie zwei gleichzeitig", 1, mostOpen)
        assertEquals(listOf("a /api/control/stop"), commands)
        val result = stop.operation.value.result!!
        assertEquals(Delivery.NO_ANSWER, result.delivery)
        assertEquals(true, result.confirmed)
    }

    /**
     * Den Zustand liest die App erst, wenn man wieder auf dieser Anlage ist, und nur von ihr. Das
     * Ergebnis bleibt, was es war. Die andere Anlage meldet hier absichtlich das Gegenteil.
     */
    @Test
    fun theStateIsReadOnceThisPlantIsOpenAgain() = runTest {
        val seen = ArrayList<String>()
        val expected = ArrayList<String>()
        for (activate in listOf(true, false)) for (reply in listOf(accepted, null)) {
            commands.clear()
            opened.clear()
            answer = reply
            answerAfterMs = if (reply == null) 300_000 else 900
            plantStops.clear()
            plantStops["b"] = !activate
            prefs.selectedId = "a"
            val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
            m.activate()
            runCurrent()
            val stop = m.selected!!.emergencyStop
            stop.start(activate)
            advanceTimeBy(1_000)
            m.select("b")
            advanceTimeBy(120_000)
            runCurrent()
            val away = stop.operation.value.result
            val delivery = if (reply == null) Delivery.NO_ANSWER else Delivery.ANSWERED
            expected += "auslösen=$activate $delivery: weg=null, zurück=$activate, $delivery, andere=${StopOperation()}"
            plantStops["a"] = activate
            m.select("a")
            advanceTimeBy(20_000)
            runCurrent()
            val back = stop.operation.value.result
            m.select("b")
            val other = m.selected!!.emergencyStop.operation.value
            seen += "auslösen=$activate ${away?.delivery}: weg=${away?.confirmed}, zurück=${back?.confirmed}, " +
                "${back?.delivery}, andere=$other"
            assertEquals(1, commands.size)
            m.deactivate()
            runCurrent()
        }
        assertEquals(expected.joinToString("\n"), seen.joinToString("\n"))
    }

    @Test
    fun removingThePlantDeletesItsKeyAndSelectsTheNext() = runTest {
        val m = model(Storage(Loaded.Systems(listOf(plant("a"), plant("b")))))
        m.activate()
        runCurrent()
        assertTrue(m.remove("a"))
        runCurrent()
        assertEquals(listOf("key.a"), deletedKeys)
        assertEquals(listOf("b"), open)
        assertEquals(listOf("a"), prefs.forgotten)
    }
}
