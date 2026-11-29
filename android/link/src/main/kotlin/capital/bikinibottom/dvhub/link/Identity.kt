// Identity.kt: Geräteschlüssel (ECDSA P-256) und Signaturprüfung.
//
// Signiert und geprüft wird mit der Plattform (JCA). Auf dem Gerät liegt der private
// Schlüssel im Android Keystore (Modul :shared, KeystoreSigner). Er verlässt ihn nie;
// diese Bibliothek kennt nur die Schnittstelle `LinkSigner`.
// Punktprüfung und Umrechnung r‖s ↔ DER übernimmt Bouncy Castle (kein Eigenbau).

package capital.bikinibottom.dvhub.link

import org.bouncycastle.asn1.x9.X9ECParameters
import org.bouncycastle.crypto.ec.CustomNamedCurves
import org.bouncycastle.crypto.signers.PlainDSAEncoding
import org.bouncycastle.crypto.signers.StandardDSAEncoding
import java.math.BigInteger
import java.security.AlgorithmParameters
import java.security.GeneralSecurityException
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.PrivateKey
import java.security.PublicKey
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec

interface LinkSigner {
    /** Öffentlicher Schlüssel, unkomprimiert (65 Byte, 0x04‖X‖Y). */
    val publicRaw: ByteArray

    /** ECDSA P-256 über SHA-256(data), roh r‖s (64 Byte). */
    fun sign(data: ByteArray): ByteArray
}

val LinkSigner.id: String get() = keyId(publicRaw)

/** Kurz-ID: erste 16 Byte von SHA-256(Schlüssel), base64url (22 Zeichen). */
fun keyId(publicRaw: ByteArray): String = Base64Url.encode(sha256(publicRaw).copyOf(16))

object P256 {
    private val curve: X9ECParameters = CustomNamedCurves.getByName("P-256")
    private val order: BigInteger = curve.n

    val spec: ECParameterSpec by lazy {
        AlgorithmParameters.getInstance("EC").run {
            init(ECGenParameterSpec("secp256r1"))
            getParameterSpec(ECParameterSpec::class.java)
        }
    }

    private fun fixed32(n: BigInteger): ByteArray {
        val b = n.toByteArray()
        val out = ByteArray(32)
        val len = minOf(b.size, 32)
        b.copyInto(out, 32 - len, b.size - len, b.size)
        return out
    }

    fun rawPublic(key: PublicKey): ByteArray {
        val w = (key as? ECPublicKey)?.w ?: throw LinkException.BadPublicKey()
        if (key.params.order != order) throw LinkException.BadPublicKey()
        return byteArrayOf(4) + fixed32(w.affineX) + fixed32(w.affineY)
    }

    /** Prüft Form und dass der Punkt auf der Kurve liegt. */
    fun publicKey(raw: ByteArray): PublicKey {
        if (raw.size != 65 || raw[0] != 4.toByte()) throw LinkException.BadPublicKey()
        val point = try {
            curve.curve.decodePoint(raw).normalize()
        } catch (_: IllegalArgumentException) {
            throw LinkException.BadPublicKey()
        }
        if (!point.isValid || point.isInfinity) throw LinkException.BadPublicKey()
        val w = ECPoint(point.affineXCoord.toBigInteger(), point.affineYCoord.toBigInteger())
        return KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(w, spec))
    }

    /** DER (JCA, Android Keystore) → roh r‖s (Protokoll). */
    fun derToRaw(der: ByteArray): ByteArray {
        val (r, s) = StandardDSAEncoding.INSTANCE.decode(order, der)
        return PlainDSAEncoding.INSTANCE.encode(order, r, s)
    }

    fun rawToDer(raw: ByteArray): ByteArray {
        val (r, s) = PlainDSAEncoding.INSTANCE.decode(order, raw)
        return StandardDSAEncoding.INSTANCE.encode(order, r, s)
    }
}

fun verifySignature(publicRaw: ByteArray, data: ByteArray, signature: ByteArray): Boolean {
    if (signature.size != 64) return false
    return try {
        Signature.getInstance("SHA256withECDSA").run {
            initVerify(P256.publicKey(publicRaw))
            update(data)
            verify(P256.rawToDer(signature))
        }
    } catch (_: LinkException) {
        false
    } catch (_: GeneralSecurityException) {
        false
    } catch (_: IllegalArgumentException) {
        // r oder s außerhalb des erlaubten Bereichs
        false
    }
}

/** Software-Schlüssel, nur für Tests. Auf dem Gerät signiert der Android Keystore. */
class SoftwareSigner(private val privateKey: PrivateKey, publicKey: PublicKey) : LinkSigner {
    override val publicRaw: ByteArray = P256.rawPublic(publicKey)

    override fun sign(data: ByteArray): ByteArray = Signature.getInstance("SHA256withECDSA").run {
        initSign(privateKey)
        update(data)
        P256.derToRaw(sign())
    }

    companion object {
        fun generate(): SoftwareSigner {
            val pair = KeyPairGenerator.getInstance("EC").run {
                initialize(ECGenParameterSpec("secp256r1"))
                generateKeyPair()
            }
            return SoftwareSigner(pair.private, pair.public)
        }
    }
}
