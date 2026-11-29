package capital.bikinibottom.dvhub.shared

import capital.bikinibottom.dvhub.link.Base64Url
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkSigner
import capital.bikinibottom.dvhub.link.SoftwareSigner
import capital.bikinibottom.dvhub.link.framed
import capital.bikinibottom.dvhub.link.id
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.shared.CredentialRepository.Renewal
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import kotlinx.serialization.json.JsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

class CredentialRepositoryTest {
    private val box = SoftwareSigner.generate()
    private val dev = SoftwareSigner.generate()

    /** Die Datei auf dem Gerät: überlebt einen beendeten Prozess. */
    private class Disk(@Volatile var content: Loaded) : SealedStorage {
        var works = true
        var dieBeforeCommit = false
        var writes = 0
        override fun load() = content
        override fun save(list: List<LinkCredentials>): Boolean {
            if (dieBeforeCommit) throw ProcessDied()
            if (!works) return false
            // Macht fehlende Sperren sichtbar: Zwischen Lesen und Schreiben liegt Zeit.
            Thread.sleep(2)
            writes++
            content = Loaded.Systems(list)
            return true
        }
        override fun reset() { content = Loaded.Systems(emptyList()) }
    }

    private class ProcessDied : RuntimeException()

    private fun ticket(exp: Long, signer: LinkSigner = box, device: String = dev.id): JsonObject {
        val sig = signer.sign(framed("dvhub-ticket-v1", signer.id, device, exp))
        return jsonOf(
            "v" to 1, "box" to Base64Url.encode(signer.publicRaw), "dev" to device, "exp" to exp,
            "sig" to Base64Url.encode(sig),
        )
    }

    private val paired = LinkCredentials(
        Base64Url.encode(box.publicRaw), box.id, "Anlage", dev.id, "Handy", listOf("read"), ticket(2_000_000_000),
        "mk", "wss://alt.invalid/v1/ws", emptyList(), "key.1",
    )
    private val renewed = paired.copy(ticket = ticket(2_000_000_001), relay = "wss://neu.invalid/v1/ws")

    private fun Disk.systems() = (content as Loaded.Systems).list

    @Test
    fun renewalIsSavedAndPublished() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        val repo = CredentialRepository(disk)
        assertEquals(Renewal.SAVED, repo.renew(paired, renewed))
        assertEquals(listOf(renewed), disk.systems())
        assertEquals(Loaded.Systems(listOf(renewed)), repo.state.value)
        assertEquals(Renewal.SAVED, repo.renew(renewed, renewed))
        assertEquals("Ohne Änderung kein Schreiben", 1, disk.writes)
    }

    @Test
    fun unpairedPlantNeverComesBack() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        val repo = CredentialRepository(disk)
        assertEquals(paired, repo.remove(paired.id))
        assertEquals(Renewal.OUTDATED, repo.renew(paired, renewed))
        assertTrue(disk.systems().isEmpty())
        assertNull(repo.remove(paired.id))
    }

    @Test
    fun lateAnswerNeverReplacesANewPairing() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        val repo = CredentialRepository(disk)
        val again = paired.copy(keyRef = "key.2", mailboxKey = "mk2")
        assertEquals(paired, repo.adopt(again)?.replaced)
        assertEquals(Renewal.OUTDATED, repo.renew(paired, renewed))
        assertEquals(listOf(again), disk.systems())
    }

    @Test
    fun foreignIdentityOrForgedTicketIsRejected() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        val repo = CredentialRepository(disk)
        val stranger = SoftwareSigner.generate()
        val bad = listOf(
            renewed.copy(keyRef = "key.2"),
            renewed.copy(devId = stranger.id),
            renewed.copy(boxId = stranger.id),
            renewed.copy(mailboxKey = "fremd"),
            renewed.copy(ticket = jsonOf("v" to 1)),
            renewed.copy(ticket = ticket(2_000_000_001, signer = stranger)),
            renewed.copy(ticket = ticket(2_000_000_001, device = stranger.id)),
        )
        for (b in bad) assertEquals(Renewal.REJECTED, repo.renew(paired, b))
        assertEquals(listOf(paired), disk.systems())
        assertEquals(0, disk.writes)
    }

    @Test
    fun concurrentRenewalsWriteExactlyOnce() {
        val other = paired.copy(boxId = "andere", keyRef = "key.9")
        val disk = Disk(Loaded.Systems(listOf(other, paired)))
        val repo = CredentialRepository(disk)
        val results = parallel(8) { i -> repo.renew(paired, paired.copy(ticket = ticket(2_000_000_001L + i))) }
        assertEquals(1, results.count { it == Renewal.SAVED })
        assertEquals(7, results.count { it == Renewal.OUTDATED })
        assertEquals(1, disk.writes)
        assertEquals("andere Anlage unverändert", other, disk.systems().first())
    }

    @Test
    fun renewalAndUnpairingAtTheSameTimeNeverBringThePlantBack() {
        repeat(40) {
            val other = paired.copy(boxId = "andere", keyRef = "key.9")
            val disk = Disk(Loaded.Systems(listOf(paired, other)))
            val repo = CredentialRepository(disk)
            parallel(2) { i -> if (i == 0) repo.renew(paired, renewed) else repo.remove(paired.id) }
            assertEquals(listOf(other), disk.systems())
        }
    }

    @Test
    fun processDeathBeforeCommitKeepsTheOldWorkingState() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        disk.dieBeforeCommit = true
        val died = runCatching { CredentialRepository(disk).renew(paired, renewed) }
        assertTrue(died.exceptionOrNull() is ProcessDied)
        disk.dieBeforeCommit = false
        // Neuer Prozess: alter Stand, die nächste Begrüßung erneuert ihn.
        val repo = CredentialRepository(disk)
        assertEquals(Loaded.Systems(listOf(paired)), repo.load())
        assertEquals(Renewal.SAVED, repo.renew(paired, renewed))
    }

    @Test
    fun lockedOrDamagedStorageIsNeverOverwritten() {
        for (state in listOf(Loaded.Locked, Loaded.Damaged)) {
            val disk = Disk(state)
            val repo = CredentialRepository(disk)
            assertEquals(Renewal.UNAVAILABLE, repo.renew(paired, renewed))
            assertNull(repo.adopt(paired))
            assertNull(repo.remove(paired.id))
            assertEquals(state, disk.content)
        }
        val locked = Disk(Loaded.Locked)
        assertFalse(CredentialRepository(locked).resetDamaged())
        assertEquals(Loaded.Locked, locked.content)
        val damaged = CredentialRepository(Disk(Loaded.Damaged))
        assertTrue(damaged.resetDamaged())
        assertNotNull(damaged.adopt(paired))
    }

    @Test
    fun failedWriteChangesNothing() {
        val disk = Disk(Loaded.Systems(listOf(paired)))
        val repo = CredentialRepository(disk)
        repo.load()
        disk.works = false
        assertEquals(Renewal.UNAVAILABLE, repo.renew(paired, renewed))
        assertNull(repo.remove(paired.id))
        assertEquals(Loaded.Systems(listOf(paired)), repo.state.value)
    }

    private fun <T> parallel(n: Int, block: (Int) -> T): List<T> {
        val pool = Executors.newFixedThreadPool(n)
        val start = CountDownLatch(1)
        try {
            val futures = (0 until n).map { i ->
                pool.submit<T> {
                    start.await()
                    block(i)
                }
            }
            start.countDown()
            return futures.map { it.get(10, TimeUnit.SECONDS) }
        } finally {
            pool.shutdownNow()
        }
    }
}
