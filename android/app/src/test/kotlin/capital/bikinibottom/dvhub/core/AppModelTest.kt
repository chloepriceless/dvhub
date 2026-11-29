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
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.shared.CredentialRepository
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import capital.bikinibottom.dvhub.shared.SealedStorage
import kotlinx.coroutines.ExperimentalCoroutinesApi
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

    private class Conn(val id: String) : PlantConnection {
        private val sink = Channel<LinkEvent>(Channel.UNLIMITED)
        var closed = false
        override val events = sink.receiveAsFlow()
        override val route = LinkRoute("demo://x", LinkRoute.Kind.DEMO)
        fun emit(e: LinkEvent) = sink.trySend(e)
        override suspend fun isSessionReady() = !closed
        override suspend fun subscribe(live: Boolean, intervalMs: Int) = Unit
        override suspend fun fetchMailbox(timeoutMs: Long) = emptyList<MailboxItem>()
        override suspend fun ackMailbox(ids: List<String>) = Unit
        override suspend fun request(method: String, path: String, body: JsonElement?, timeoutMs: Long): LinkResponse =
            throw LinkException.BoxOffline()
        override suspend fun close() {
            closed = true
            sink.close()
        }
    }

    private val opened = ArrayList<Conn>()
    private val open get() = opened.filter { !it.closed }.map { it.id }

    private val dialer = object : PlantDialer {
        override val confirmsOnDevice = true
        override fun routes(credentials: LinkCredentials) = listOf(LinkRoute("ws://x", LinkRoute.Kind.LAN))
        override fun prepare(credentials: LinkCredentials) = Connect {
            Conn(credentials.id).also { c ->
                c.emit(LinkEvent.Connected(jsonOf("t" to "welcome")))
                opened += c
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
    ) = AppModel(repository, prefs, demo, { deletedKeys += it }, dialer, backgroundScope)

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
