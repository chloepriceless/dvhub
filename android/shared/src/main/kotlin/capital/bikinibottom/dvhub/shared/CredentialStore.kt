// CredentialStore.kt: gekoppelte Anlagen, verschlüsselt mit einem Schlüssel aus dem Keystore.
//
// AES-256-GCM, der Schlüssel ist nicht exportierbar und nur bei entsperrtem Gerät nutzbar. Die
// Datei liegt in noBackupFilesDir und kommt damit nie in eine Sicherung oder auf ein anderes
// Gerät (zusätzlich allowBackup=false und Ausschlussregeln im Manifest).
//
// „Gesperrt“ und „nicht mehr lesbar“ sind verschiedene Zustände. Solange die Liste nicht gelesen
// ist, darf nichts gespeichert werden: Sonst überschriebe eine leere Liste die Kopplungen.
// Geändert wird nur über CredentialRepository.

package capital.bikinibottom.dvhub.shared

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.decodeJson
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import java.io.File
import java.io.IOException
import java.security.GeneralSecurityException
import java.security.ProviderException
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class CredentialStore(context: Context, name: String = "systems") : SealedStorage {
    sealed interface Loaded {
        data class Systems(val list: List<LinkCredentials>) : Loaded

        /** Gerade nicht lesbar (z. B. Gerät gesperrt): später noch einmal versuchen. */
        data object Locked : Loaded

        /** Endgültig nicht mehr lesbar. Nur `reset` auf ausdrücklichen Wunsch hilft, dann neu koppeln. */
        data object Damaged : Loaded
    }

    private val file = AtomicFile(File(context.noBackupFilesDir, "$name.v1"))
    private val alias = "dvhub.store.$name"
    private val aad = "dvhub-android-store-v1:$name".toByteArray()

    private val exists get() = file.baseFile.exists() || File("${file.baseFile.path}.bak").exists()

    @Synchronized
    override fun load(): Loaded {
        if (!exists) return Loaded.Systems(emptyList())
        return try {
            val key = existingKey() ?: return Loaded.Damaged
            val data = file.readFully()
            if (data.size < 1 + IV_LENGTH + TAG_BITS / 8 || data[0] != VERSION) return Loaded.Damaged
            val cipher = Cipher.getInstance(TRANSFORMATION).apply {
                init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BITS, data, 1, IV_LENGTH))
                updateAAD(aad)
            }
            val plain = cipher.doFinal(data, 1 + IV_LENGTH, data.size - 1 - IV_LENGTH)
            val root = decodeJson(plain.toString(Charsets.UTF_8))
            val entries = root["systems"].array
            if (root["v"].long != 1L || entries == null) return Loaded.Damaged
            val list = entries.mapNotNull(LinkCredentials::fromJson)
            // Einen unlesbaren Eintrag nicht still weglassen: Das nächste Speichern löschte ihn.
            if (list.size == entries.size) Loaded.Systems(list) else Loaded.Damaged
        } catch (_: AEADBadTagException) {
            Loaded.Damaged
        } catch (_: KeyPermanentlyInvalidatedException) {
            Loaded.Damaged
        } catch (_: LinkException) {
            Loaded.Damaged
        } catch (_: GeneralSecurityException) {
            Loaded.Locked
        } catch (_: ProviderException) {
            Loaded.Locked
        } catch (_: IOException) {
            Loaded.Locked
        }
    }

    /** Speichert die ganze Liste oder nichts. Nur nach erfolgreichem `load` aufrufen. */
    @Synchronized
    override fun save(list: List<LinkCredentials>): Boolean {
        val plain = jsonOf("v" to 1, "systems" to list.map { it.toJson() }).encoded().toByteArray()
        val sealed = try {
            val cipher = Cipher.getInstance(TRANSFORMATION).apply {
                // Der Keystore erzeugt die IV selbst und lässt keine fremde zu.
                init(Cipher.ENCRYPT_MODE, existingKey() ?: createKey())
                updateAAD(aad)
            }
            val body = cipher.doFinal(plain)
            check(cipher.iv.size == IV_LENGTH)
            byteArrayOf(VERSION) + cipher.iv + body
        } catch (_: GeneralSecurityException) {
            return false
        } catch (_: ProviderException) {
            return false
        }
        val out = try {
            file.startWrite()
        } catch (_: IOException) {
            return false
        }
        return try {
            out.write(sealed)
            file.finishWrite(out)
            true
        } catch (_: IOException) {
            file.failWrite(out)
            false
        }
    }

    /** Nur auf ausdrücklichen Wunsch nach `Damaged`: danach muss neu gekoppelt werden. */
    @Synchronized
    override fun reset() {
        file.delete()
        try {
            androidKeyStore().deleteEntry(alias)
        } catch (_: GeneralSecurityException) {
            // Beim nächsten Speichern entsteht ein neuer Schlüssel oder `save` meldet den Fehler.
        }
    }

    private fun existingKey(): SecretKey? = androidKeyStore().getKey(alias, null) as? SecretKey

    private fun createKey(): SecretKey {
        val spec = KeyGenParameterSpec.Builder(
            alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setKeySize(256)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setUnlockedDeviceRequired(true)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE).run {
            init(spec)
            generateKey()
        }
    }

    private companion object {
        const val VERSION: Byte = 1
        const val IV_LENGTH = 12
        const val TAG_BITS = 128
        const val TRANSFORMATION = "AES/GCM/NoPadding"
    }
}
