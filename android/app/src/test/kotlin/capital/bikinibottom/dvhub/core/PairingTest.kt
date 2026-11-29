package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.Base64Url
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.SoftwareSigner
import capital.bikinibottom.dvhub.link.jsonOf
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

@OptIn(ExperimentalCoroutinesApi::class)
class PairingTest {
    private val box = SoftwareSigner.generate()
    private val qr = "dvhub://pair?v=1&b=${Base64Url.encode(box.publicRaw)}" +
        "&s=${Base64Url.encode(ByteArray(32) { 7 })}&e=2000000000&n=Test&r=wss%3A%2F%2Frelay.invalid%2Fv1%2Fws"

    private class Keys : PairingKeys {
        override var hasScreenLock = true
        var hardware = true
        val created = ArrayList<String>()
        val deleted = ArrayList<String>()
        override fun create(): PairingKeys.Key {
            created += "key${created.size}"
            return PairingKeys.Key(SoftwareSigner.generate(), created.last(), hardware)
        }
        override fun delete(ref: String) { deleted += ref }
    }

    private val keys = Keys()
    private val adopted = ArrayList<LinkCredentials>()
    private var connects = 0
    private var saves = true

    private val credentials = LinkCredentials(
        "pub", "box", "Meine Anlage", "dev", "Handy", listOf("read"), jsonOf("v" to 1), "key", null, emptyList(),
    )

    private fun pairing(now: Long = 1_900_000_000, result: suspend () -> LinkCredentials = { credentials }) = Pairing(
        keys,
        pair = { _, _, onWait ->
            connects++
            onWait("123456")
            result()
        },
        adopt = { c -> saves.also { if (it) adopted += c } },
        now = { Instant.ofEpochSecond(now) },
    )

    @Test
    fun successStoresTheKeyReferenceAndKeepsTheKey() = runTest {
        val p = pairing()
        p.start(qr)
        assertEquals(PairState.Done("Meine Anlage"), p.state.value)
        assertEquals("key0", adopted.single().keyRef)
        assertTrue(keys.deleted.isEmpty())
    }

    @Test
    fun withoutScreenLockNothingIsCreatedOrSent() = runTest {
        keys.hasScreenLock = false
        val p = pairing()
        p.start(qr)
        assertEquals(PairState.NeedsScreenLock, p.state.value)
        assertTrue(keys.created.isEmpty())
        assertEquals(0, connects)
    }

    @Test
    fun softwareKeyIsNeverUsedWithoutConsent() = runTest {
        keys.hardware = false
        val p = pairing()
        val job = launch { p.start(qr) }
        runCurrent()
        assertEquals(PairState.WeakKey, p.state.value)
        assertEquals("Vor der Antwort wird nicht verbunden", 0, connects)
        p.acceptWeakKey(false)
        job.join()
        assertEquals(PairState.Idle, p.state.value)
        assertEquals(keys.created, keys.deleted)
        assertEquals(0, connects)

        val again = launch { p.start(qr) }
        runCurrent()
        p.acceptWeakKey(true)
        again.join()
        assertEquals(PairState.Done("Meine Anlage"), p.state.value)
        assertEquals(1, connects)
    }

    @Test
    fun everyFailureDeletesTheUnusedKey() = runTest {
        val denied = pairing { throw LinkException.PairingDenied() }
        denied.start(qr)
        assertEquals(PairState.Failed("In DVhub abgelehnt."), denied.state.value)
        saves = false
        val unsaved = pairing()
        unsaved.start(qr)
        assertTrue(unsaved.state.value is PairState.Failed)
        val cancelled = pairing { awaitCancellation() }
        val job = launch { cancelled.start(qr) }
        runCurrent()
        assertEquals(PairState.WaitingForApproval("Test", "123456"), cancelled.state.value)
        job.cancel()
        job.join()
        assertEquals(PairState.Idle, cancelled.state.value)
        assertEquals(3, keys.created.size)
        assertEquals(keys.created, keys.deleted)
        assertTrue(adopted.isEmpty())
    }

    @Test
    fun expiredOrForeignCodesNeverConnect() = runTest {
        val expired = pairing(now = 2_000_000_000)
        expired.start(qr)
        assertTrue(expired.state.value is PairState.Failed)
        val foreign = pairing()
        foreign.start("https://example.org")
        assertEquals(PairState.Failed("Kein DVhub-Kopplungscode"), foreign.state.value)
        assertEquals(0, connects)
        assertTrue(keys.created.isEmpty())
    }

    @Test
    fun secondTapStartsNoSecondPairing() = runTest {
        val p = pairing { awaitCancellation() }
        val first = launch { p.start(qr) }
        runCurrent()
        p.start(qr)
        p.reset()
        assertEquals(1, connects)
        assertTrue(p.state.value is PairState.WaitingForApproval)
        first.cancel()
    }
}
