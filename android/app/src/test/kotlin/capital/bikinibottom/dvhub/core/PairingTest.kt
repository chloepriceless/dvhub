package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.Base64Url
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.PairPayload
import capital.bikinibottom.dvhub.link.SoftwareSigner
import capital.bikinibottom.dvhub.link.jsonOf
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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

    /** Läuft wie `elapsedRealtime`; `sleepMs` ist Zeit im Ruhezustand, in der kein Timer läuft. */
    private var sleepMs = 0L

    private fun TestScope.pairing(now: Long = 1_900_000_000, result: suspend () -> LinkCredentials = { credentials }) = Pairing(
        keys,
        pair = { _, _, onWait ->
            connects++
            onWait("123456")
            result()
        },
        adopt = { c -> saves.also { if (it) adopted += c } },
        now = { Instant.ofEpochSecond(now) },
        scope = backgroundScope,
        elapsed = { testScheduler.currentTime + sleepMs },
    )

    private suspend fun Pairing.begin(text: String) {
        recognize(text)
        start()
    }

    /** Der Teil des Codes, der nirgends zu sehen sein darf. */
    private val secret = Base64Url.encode(ByteArray(32) { 7 })

    @Test
    fun recognizedCodeNeverExposesItsSecretAndDoesNotConnect() = runTest {
        val p = pairing()
        assertTrue(p.recognize(qr))
        val offer = p.offer.value!!
        assertEquals("Test", offer.name)
        assertEquals("relay.invalid", offer.relay)
        assertEquals(0, connects)
        for (shown in listOf(offer.toString(), p.state.value.toString(), p.toString())) {
            assertFalse(shown.contains(secret) || shown.contains("dvhub://"))
        }
    }

    @Test
    fun secretIsWipedAfterEveryAttemptAndWhenDiscarded() = runTest {
        var used: ByteArray? = null
        fun withProbe(result: suspend () -> LinkCredentials) = Pairing(
            keys,
            pair = { payload, _, _ ->
                used = secretOf(payload)
                assertFalse("während der Kopplung gebraucht", used!!.all { it == 0.toByte() })
                result()
            },
            adopt = { true },
            now = { Instant.ofEpochSecond(1_900_000_000) },
            scope = backgroundScope,
            elapsed = { testScheduler.currentTime + sleepMs },
        )
        for (result in listOf<suspend () -> LinkCredentials>({ credentials }, { throw LinkException.PairingDenied() })) {
            val p = withProbe(result)
            p.begin(qr)
            assertTrue("danach überschrieben", used!!.all { it == 0.toByte() })
            assertNull(p.offer.value)
        }
        val replaced = withProbe { credentials }
        replaced.recognize(qr)
        replaced.discard()
        assertNull(replaced.offer.value)
        used = null
        replaced.start()
        assertNull("Ein verworfener Code koppelt nicht mehr", used)
    }

    /** Liest das private Feld, nur um das Überschreiben zu prüfen. */
    private fun secretOf(payload: PairPayload): ByteArray =
        PairPayload::class.java.getDeclaredField("secret").apply { isAccessible = true }.get(payload) as ByteArray

    @Test
    fun withoutScreenLockTheSameCodeWorksAfterwards() = runTest {
        keys.hasScreenLock = false
        val p = pairing()
        p.begin(qr)
        assertEquals(PairState.NeedsScreenLock, p.state.value)
        keys.hasScreenLock = true
        p.start()
        assertEquals(PairState.Done("Meine Anlage"), p.state.value)
    }

    @Test
    fun successStoresTheKeyReferenceAndKeepsTheKey() = runTest {
        val p = pairing()
        p.begin(qr)
        assertEquals(PairState.Done("Meine Anlage"), p.state.value)
        assertEquals("key0", adopted.single().keyRef)
        assertTrue(keys.deleted.isEmpty())
    }

    @Test
    fun withoutScreenLockNothingIsCreatedOrSent() = runTest {
        keys.hasScreenLock = false
        val p = pairing()
        p.begin(qr)
        assertEquals(PairState.NeedsScreenLock, p.state.value)
        assertTrue(keys.created.isEmpty())
        assertEquals(0, connects)
    }

    @Test
    fun softwareKeyIsNeverUsedWithoutConsent() = runTest {
        keys.hardware = false
        val p = pairing()
        val job = launch { p.begin(qr) }
        runCurrent()
        assertEquals(PairState.WeakKey, p.state.value)
        assertEquals("Vor der Antwort wird nicht verbunden", 0, connects)
        p.acceptWeakKey(false)
        job.join()
        assertEquals(PairState.Idle, p.state.value)
        assertEquals(keys.created, keys.deleted)
        assertEquals(0, connects)

        val again = launch { p.begin(qr) }
        runCurrent()
        p.acceptWeakKey(true)
        again.join()
        assertEquals(PairState.Done("Meine Anlage"), p.state.value)
        assertEquals(1, connects)
    }

    private fun Pairing.heldSecret(): ByteArray? {
        val held = Pairing::class.java.getDeclaredField("payload").apply { isAccessible = true }.get(this)
        return (held as PairPayload?)?.let(::secretOf)
    }

    /** Ohne Bildschirmsperre bleibt der Code, aber höchstens fünf Minuten. */
    @Test
    fun waitingCodeIsWipedAfterFiveMinutesWithoutUsingTheClock() = runTest {
        keys.hasScreenLock = false
        val p = pairing()
        p.begin(qr)
        val secret = p.heldSecret()!!
        advanceTimeBy(4 * 60_000L)
        assertEquals("bis zum Ablauf kann man weitermachen", PairState.NeedsScreenLock, p.state.value)
        assertFalse(secret.all { it == 0.toByte() })
        advanceTimeBy(70_000)
        assertTrue("überschrieben", secret.all { it == 0.toByte() })
        assertNull(p.offer.value)
        assertEquals(PairState.Failed("Der QR-Code ist abgelaufen. Bitte in DVhub einen neuen erzeugen."), p.state.value)
        keys.hasScreenLock = true
        p.start()
        assertEquals(0, connects)
    }

    /** Im Ruhezustand läuft kein Timer. Beim Aufwachen darf der Code trotzdem nicht mehr gelten. */
    @Test
    fun codeIsDeadAfterSleepEvenBeforeAnyTimerRuns() = runTest {
        val p = pairing()
        p.recognize(qr)
        val secret = p.heldSecret()!!
        sleepMs = 6 * 60_000L
        p.start()
        assertEquals(0, connects)
        assertTrue(secret.all { it == 0.toByte() })
        assertTrue(p.state.value is PairState.Failed)
    }

    /** Der Ablauf gilt auch, solange die Frage zum schwächeren Schlüssel offen ist. */
    @Test
    fun openQuestionDoesNotKeepTheCodeAlive() = runTest {
        keys.hardware = false
        val p = pairing()
        p.recognize(qr)
        val secret = p.heldSecret()!!
        val job = launch { p.start() }
        advanceTimeBy(6 * 60_000L)
        runCurrent()
        assertTrue("trotz offener Frage überschrieben", secret.all { it == 0.toByte() })
        assertTrue(p.state.value is PairState.Failed)
        assertTrue(job.isCompleted)
        assertEquals(0, connects)
        assertEquals("kein Schlüssel bleibt zurück", keys.created, keys.deleted)
    }

    /** `beforeCode` läuft vor der Anzeige des Vergleichscodes, also solange das Geheimnis gebraucht wird. */
    private fun TestScope.slowPairing(beforeCode: suspend () -> Unit, afterCode: suspend () -> Unit = {}) = Pairing(
        keys,
        pair = { _, _, onWait ->
            connects++
            beforeCode()
            onWait("123456")
            afterCode()
            credentials
        },
        adopt = { true },
        now = { Instant.ofEpochSecond(1_900_000_000) },
        scope = backgroundScope,
        elapsed = { testScheduler.currentTime + sleepMs },
    )

    /** Auch ein hängender Verbindungsaufbau endet mit der Frist. Das Warten auf die Freigabe nicht. */
    @Test
    fun deadlineEndsConnectingButNotTheApproval() = runTest {
        val connecting = slowPairing({ awaitCancellation() })
        connecting.recognize(qr)
        val secret = connecting.heldSecret()!!
        val job = launch { connecting.start() }
        advanceTimeBy(6 * 60_000L)
        assertTrue("überschrieben", secret.all { it == 0.toByte() })
        assertTrue(connecting.state.value.toString(), connecting.state.value is PairState.Failed)
        assertTrue(job.isCompleted)

        val approval = slowPairing({}, { delay(8 * 60_000L) })
        approval.recognize(qr)
        val used = approval.heldSecret()!!
        val waiting = launch { approval.start() }
        advanceTimeBy(1_000)
        assertTrue("schon mit dem Vergleichscode überschrieben", used.all { it == 0.toByte() })
        advanceTimeBy(6 * 60_000L)
        assertEquals(PairState.WaitingForApproval("Test", "123456"), approval.state.value)
        waiting.join()
        assertEquals(PairState.Done("Meine Anlage"), approval.state.value)
    }

    /** Seite verlassen, solange das Geheimnis noch gebraucht wird: sofort beenden und überschreiben. */
    @Test
    fun leavingThePageWipesTheCodeInEveryPhase() = runTest {
        val seen = ArrayList<String>()
        for (phase in listOf("erkannt", "ohne Sperre", "Frage", "verbindet")) {
            keys.hasScreenLock = phase != "ohne Sperre"
            keys.hardware = phase != "Frage"
            val p = slowPairing({ awaitCancellation() })
            p.recognize(qr)
            val secret = p.heldSecret()!!
            if (phase != "erkannt") launch { p.start() }
            runCurrent()
            p.leave()
            runCurrent()
            seen += "$phase: überschrieben=${secret.all { it == 0.toByte() }} ${p.state.value}"
        }
        val expected = listOf("erkannt", "ohne Sperre", "Frage", "verbindet").map { "$it: überschrieben=true Idle" }
        assertEquals(expected, seen)
        assertEquals("kein Schlüssel bleibt zurück", keys.created, keys.deleted)
    }

    /** Jeder andere Verfallsgrund, jeweils am selben Geheimnis geprüft. */
    @Test
    fun codeIsWipedAtOnceForEveryOtherReason() = runTest {
        val seen = ArrayList<String>()
        suspend fun check(name: String, p: Pairing, end: suspend (Pairing) -> Unit) {
            p.recognize(qr)
            val secret = p.heldSecret()!!
            end(p)
            runCurrent()
            seen += "$name: ${secret.all { it == 0.toByte() }}"
        }
        val noCode: suspend (String, suspend () -> LinkCredentials) -> Unit = { name, result ->
            // Ohne Vergleichscode: Nur das Ende selbst darf das Geheimnis überschreiben.
            val p = Pairing(
                keys, pair = { _, _, _ -> result() }, adopt = { saves },
                now = { Instant.ofEpochSecond(1_900_000_000) }, scope = backgroundScope,
                elapsed = { testScheduler.currentTime + sleepMs },
            )
            check(name, p) { it.start() }
        }
        noCode("Erfolg") { credentials }
        noCode("Ablehnung") { throw LinkException.PairingDenied() }
        noCode("Fehler") { throw LinkException.Timeout() }
        saves = false
        noCode("nicht gespeichert") { credentials }
        check("Abbruch", slowPairing({ awaitCancellation() })) { p ->
            val job = launch { p.start() }
            runCurrent()
            job.cancel()
        }
        check("anderer Code", pairing()) { it.recognize(qr) }
        check("„Anderen Code verwenden“", pairing()) { it.discard() }
        check("ungültiger Link", pairing()) { it.recognizeLink("dvhub://pair?v=1&b=kaputt") }
        assertEquals(emptyList<String>(), seen.filterNot { it.endsWith("true") })
        assertEquals(8, seen.size)
    }

    /** Ein neuer Code bekommt seine eigene Frist; der Ablauf des alten trifft ihn nicht. */
    @Test
    fun newCodeGetsItsOwnDeadline() = runTest {
        val p = pairing()
        p.recognize(qr)
        advanceTimeBy(4 * 60_000L)
        p.recognize(qr)
        advanceTimeBy(2 * 60_000L)
        assertFalse(p.heldSecret()!!.all { it == 0.toByte() })
        advanceTimeBy(4 * 60_000L)
        assertNull(p.heldSecret())
    }

    @Test
    fun everyFailureDeletesTheUnusedKey() = runTest {
        val denied = pairing { throw LinkException.PairingDenied() }
        denied.begin(qr)
        assertEquals(PairState.Failed("In DVhub abgelehnt."), denied.state.value)
        saves = false
        val unsaved = pairing()
        unsaved.begin(qr)
        assertTrue(unsaved.state.value is PairState.Failed)
        val cancelled = pairing { awaitCancellation() }
        val job = launch { cancelled.begin(qr) }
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
        expired.begin(qr)
        assertTrue(expired.state.value is PairState.Failed)
        val foreign = pairing()
        assertFalse(foreign.recognize("https://example.org"))
        foreign.start()
        foreign.recognizeLink("dvhub://pair?v=1&b=kaputt")
        assertEquals(PairState.Failed("Kein DVhub-Kopplungscode"), foreign.state.value)
        assertEquals(0, connects)
        assertTrue(keys.created.isEmpty())
    }

    @Test
    fun secondTapStartsNoSecondPairing() = runTest {
        val p = pairing { awaitCancellation() }
        val first = launch { p.begin(qr) }
        runCurrent()
        p.begin(qr)
        p.discard()
        assertFalse("während der Kopplung kein anderer Code", p.recognize(qr))
        assertEquals(1, connects)
        assertTrue(p.state.value is PairState.WaitingForApproval)
        first.cancel()
    }
}
