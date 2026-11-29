// KeystoreTest.kt: läuft auf Gerät oder Emulator mit dem echten Android Keystore.

package capital.bikinibottom.dvhub.shared

import android.app.KeyguardManager
import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.verifySignature
import capital.bikinibottom.dvhub.shared.CredentialStore.Loaded
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Assume.assumeFalse
import org.junit.Assume.assumeTrue
import org.junit.Test
import org.junit.runner.RunWith
import java.io.File

@RunWith(AndroidJUnit4::class)
class KeystoreTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val keys = DeviceKeys(context)
    private val store = CredentialStore(context, NAME)
    private val file = File(context.noBackupFilesDir, "$NAME.v1")
    private val secure = context.getSystemService(KeyguardManager::class.java).isDeviceSecure

    private val plant = LinkCredentials(
        "pub", "box", "Geheime Anlage", "dev", "Handy", listOf("read"), jsonOf("v" to 1, "exp" to 4_102_444_800),
        "briefkasten-schluessel", "wss://relay.invalid/v1/ws", listOf("ws://192.168.1.5/x"), "ref",
    )

    @After
    fun cleanUp() = store.reset()

    @Test
    fun deviceKeySignsForTheProtocolAndIsNotExportable() {
        assumeTrue("braucht eine Bildschirmsperre", secure)
        val created = keys.create()
        try {
            val data = "Nachricht".toByteArray()
            repeat(20) {
                assertTrue(verifySignature(created.signer.publicRaw, data, created.signer.sign(data)))
            }
            val loaded = keys.load(created.keyRef)
            assertTrue(loaded.publicRaw.contentEquals(created.signer.publicRaw))
            assertTrue(verifySignature(loaded.publicRaw, data, loaded.sign(data)))
            assertNull("Der private Schlüssel ist nicht lesbar", androidKeyStore().getKey(created.keyRef, null).encoded)
            println("Schlüsselschutz: ${keys.protection(created.keyRef)}")
        } finally {
            keys.delete(created.keyRef)
        }
        try {
            keys.load(created.keyRef)
            fail("Gelöschter Schlüssel darf nicht ladbar sein")
        } catch (_: LinkException.KeyUnavailable) {
            // erwartet
        }
    }

    @Test
    fun withoutScreenLockNoDeviceKeyIsCreated() {
        assumeFalse("nur ohne Bildschirmsperre", secure)
        try {
            keys.create()
            fail("Ohne Bildschirmsperre darf kein Schlüssel entstehen")
        } catch (_: LinkException.KeyUnavailable) {
            // erwartet
        }
    }

    @Test
    fun credentialsAreEncryptedAndSurviveANewInstance() {
        assumeTrue(secure)
        assertEquals(Loaded.Systems(emptyList()), store.load())
        assertTrue(store.save(listOf(plant)))
        assertEquals(Loaded.Systems(listOf(plant)), CredentialStore(context, NAME).load())
        val raw = file.readBytes().toString(Charsets.ISO_8859_1)
        for (secret in listOf("Geheime", "briefkasten", "relay.invalid", "192.168.1.5", "4102444800")) {
            assertFalse("$secret im Klartext", raw.contains(secret))
        }
        val first = file.readBytes()
        assertTrue(store.save(listOf(plant)))
        assertFalse("jedes Speichern mit neuer IV", first.contentEquals(file.readBytes()))
    }

    @Test
    fun changedOrTruncatedFileIsDamagedAndNotOverwritten() {
        assumeTrue(secure)
        assertTrue(store.save(listOf(plant)))
        val good = file.readBytes()
        val repository = CredentialRepository(store)
        for (bad in listOf(
            good.copyOf().also { it[it.size - 1] = (it[it.size - 1].toInt() xor 1).toByte() },
            good.copyOf().also { it[5] = (it[5].toInt() xor 1).toByte() },
            good.copyOf(10),
            ByteArray(0),
        )) {
            file.writeBytes(bad)
            assertEquals(Loaded.Damaged, store.load())
            assertNull(repository.adopt(plant))
            assertTrue("unverändert", bad.contentEquals(file.readBytes()))
        }
        file.writeBytes(good)
        assertEquals("Es ging nichts verloren", Loaded.Systems(listOf(plant)), store.load())
    }

    @Test
    fun lostStoreKeyIsDamagedUntilTheUserResets() {
        assumeTrue(secure)
        assertTrue(store.save(listOf(plant)))
        androidKeyStore().deleteEntry("dvhub.store.$NAME")
        assertEquals(Loaded.Damaged, store.load())
        val repository = CredentialRepository(store)
        assertNull(repository.adopt(plant))
        assertTrue(repository.resetDamaged())
        assertTrue(repository.adopt(plant) != null)
        assertEquals(Loaded.Systems(listOf(plant)), store.load())
    }

    /** Beim Schreiben beendet: AtomicFile lässt eine halbe neue Datei neben der alten liegen. */
    @Test
    fun interruptedWriteKeepsTheOldState() {
        assumeTrue(secure)
        assertTrue(store.save(listOf(plant)))
        File("${file.path}.new").writeBytes(ByteArray(40) { 1 })
        assertEquals(Loaded.Systems(listOf(plant)), CredentialStore(context, NAME).load())
    }

    private companion object {
        const val NAME = "test"
    }
}
