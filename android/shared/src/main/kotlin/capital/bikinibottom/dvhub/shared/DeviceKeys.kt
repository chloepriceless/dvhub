// DeviceKeys.kt: Geräteschlüssel (ECDSA P-256) im Android Keystore.
//
// Der private Schlüssel entsteht im Keystore und verlässt ihn nie. Er ist nur bei entsperrtem
// Gerät nutzbar. Hat das Gerät einen Sicherheitschip (StrongBox), liegt er dort, sonst in der
// vom Gerät angebotenen Umgebung; `protection` sagt, in welcher.

package capital.bikinibottom.dvhub.shared

import android.app.KeyguardManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkSigner
import capital.bikinibottom.dvhub.link.P256
import java.security.GeneralSecurityException
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.ProviderException
import java.security.Signature
import java.security.spec.ECGenParameterSpec
import java.util.UUID

internal const val ANDROID_KEYSTORE = "AndroidKeyStore"

internal fun androidKeyStore(): KeyStore = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }

class KeystoreSigner internal constructor(
    private val privateKey: PrivateKey,
    override val publicRaw: ByteArray,
) : LinkSigner {
    override fun sign(data: ByteArray): ByteArray = try {
        Signature.getInstance("SHA256withECDSA").run {
            initSign(privateKey)
            update(data)
            P256.derToRaw(sign())
        }
    } catch (e: GeneralSecurityException) {
        // Zum Beispiel Gerät gesperrt. Nur die Art des Fehlers, nie Inhalte.
        throw LinkException.KeyUnavailable(e.javaClass.simpleName)
    } catch (e: ProviderException) {
        throw LinkException.KeyUnavailable(e.javaClass.simpleName)
    }
}

class DeviceKeys(context: Context) {
    enum class Protection { STRONGBOX, TRUSTED_ENVIRONMENT, SOFTWARE, UNKNOWN }

    /** `protection` prüfen: SOFTWARE und UNKNOWN nie ohne ausdrückliche Zustimmung verwenden. */
    class Created(val signer: LinkSigner, val keyRef: String)

    private val keyguard = context.getSystemService(KeyguardManager::class.java)

    /**
     * Ohne Bildschirmsperre hat „nur bei entsperrtem Gerät“ keine Wirkung. Deshalb wird nur mit
     * eingerichteter Sperre gekoppelt. Wird sie später entfernt, kann Android den Schlüssel
     * verwerfen. Das zeigt die App mit „Neu koppeln“ an.
     */
    val hasScreenLock: Boolean get() = keyguard.isDeviceSecure

    private val hasStrongBox =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_STRONGBOX_KEYSTORE)

    /** Neuer Schlüssel für eine Kopplung. */
    fun create(): Created {
        if (!hasScreenLock) throw LinkException.KeyUnavailable("Bildschirmsperre fehlt")
        val alias = PREFIX + UUID.randomUUID()
        try {
            if (hasStrongBox) {
                try {
                    return generate(alias, strongBox = true)
                } catch (_: StrongBoxUnavailableException) {
                    // Chip belegt oder ohne Platz: normale Keystore-Umgebung, gleicher Schutz sonst.
                }
            }
            return generate(alias, strongBox = false)
        } catch (e: GeneralSecurityException) {
            delete(alias)
            throw LinkException.KeyUnavailable(e.javaClass.simpleName)
        } catch (e: ProviderException) {
            delete(alias)
            throw LinkException.KeyUnavailable(e.javaClass.simpleName)
        }
    }

    private fun generate(alias: String, strongBox: Boolean): Created {
        val spec = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .setUnlockedDeviceRequired(true)
            .setIsStrongBoxBacked(strongBox)
            .build()
        val pair = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, ANDROID_KEYSTORE).run {
            initialize(spec)
            generateKeyPair()
        }
        return Created(KeystoreSigner(pair.private, P256.rawPublic(pair.public)), alias)
    }

    fun load(keyRef: String): LinkSigner {
        try {
            val store = androidKeyStore()
            val key = store.getKey(keyRef, null) as? PrivateKey
            val public = store.getCertificate(keyRef)?.publicKey
            if (key == null || public == null) throw LinkException.KeyUnavailable("fehlt")
            return KeystoreSigner(key, P256.rawPublic(public))
        } catch (e: GeneralSecurityException) {
            throw LinkException.KeyUnavailable(e.javaClass.simpleName)
        } catch (e: ProviderException) {
            throw LinkException.KeyUnavailable(e.javaClass.simpleName)
        }
    }

    fun delete(keyRef: String) {
        if (!keyRef.startsWith(PREFIX)) return
        try {
            androidKeyStore().deleteEntry(keyRef)
        } catch (_: GeneralSecurityException) {
            // Bleibt ein ungenutzter Schlüssel liegen, kommt ohne Zugangsdaten niemand damit weiter.
        }
    }

    /** Wo der Schlüssel liegt, für die Anzeige unter „System“. */
    fun protection(keyRef: String): Protection = try {
        val key = androidKeyStore().getKey(keyRef, null) as PrivateKey
        val info = KeyFactory.getInstance(key.algorithm, ANDROID_KEYSTORE).getKeySpec(key, KeyInfo::class.java)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            when (info.securityLevel) {
                KeyProperties.SECURITY_LEVEL_STRONGBOX -> Protection.STRONGBOX
                KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT -> Protection.TRUSTED_ENVIRONMENT
                KeyProperties.SECURITY_LEVEL_SOFTWARE -> Protection.SOFTWARE
                else -> Protection.UNKNOWN
            }
        } else {
            @Suppress("DEPRECATION")
            if (info.isInsideSecureHardware) Protection.TRUSTED_ENVIRONMENT else Protection.SOFTWARE
        }
    } catch (_: Exception) {
        Protection.UNKNOWN
    }

    companion object {
        internal const val PREFIX = "dvhub.device."
    }
}
