// LinkCrypto.kt: Sitzungsschlüssel, Handshakes, Ticket, Briefkasten.
// Bit-genau wie dvhub/services/mobile-link/crypto.js (Prüfwerte:
// dvhub/test/fixtures/mobile-link-vectors.json).
//
// X25519, HKDF-SHA256 und ChaCha20-Poly1305 kommen aus Bouncy Castle: Android bietet X25519
// nicht auf allen Versionen ab minSdk an, und so rechnen Gerät und JVM-Tests denselben Code.
// Nur die Klassen der „Lightweight API“, kein eingetragener JCA-Provider.
//
// Schlüsselmaterial in eigenen Feldern wird nach Gebrauch überschrieben (`wipe`). Das ist nur
// bestmöglich: Kopien der Laufzeit (GC) und Felder in Bouncy Castle erreicht es nicht.

package capital.bikinibottom.dvhub.link

import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import org.bouncycastle.crypto.InvalidCipherTextException
import org.bouncycastle.crypto.digests.SHA256Digest
import org.bouncycastle.crypto.generators.HKDFBytesGenerator
import org.bouncycastle.crypto.modes.ChaCha20Poly1305
import org.bouncycastle.crypto.params.AEADParameters
import org.bouncycastle.crypto.params.HKDFParameters
import org.bouncycastle.crypto.params.KeyParameter
import org.bouncycastle.crypto.params.X25519PrivateKeyParameters
import org.bouncycastle.crypto.params.X25519PublicKeyParameters
import java.nio.ByteBuffer
import java.security.SecureRandom
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

const val PROTOCOL_VERSION = 1

internal object Labels {
    const val RELAY_AUTH = "dvhub-relay-auth-v1"
    const val TICKET = "dvhub-ticket-v1"
    const val PAIR_TOKEN = "dvhub-link-pair-token-v1"
    const val HANDSHAKE = "dvhub-link-hs-v1"
    const val HANDSHAKE_KEYS = "dvhub-link-keys-v1"
    const val PAIR = "dvhub-link-pair-v1"
    const val PAIR_KEYS = "dvhub-link-pair-keys-v1"
    const val MAILBOX = "dvhub-mbox-v1"
    const val PAIR_CODE = "dvhub-pair-code-v1"
}

private const val TAG_LENGTH = 16

// ── Grundbausteine ──────────────────────────────────────────────────────────

private val random = SecureRandom()

internal fun ByteArray.wipe() = fill(0)

internal fun randomBytes(n: Int): ByteArray = ByteArray(n).also(random::nextBytes)

/** Kurzlebiger Schlüssel einer Verbindung. `seed` nur für Prüfwerte vorgeben. */
internal class Ephemeral(seed: ByteArray? = null) {
    private val key: X25519PrivateKeyParameters

    init {
        if (seed != null && seed.size != 32) throw LinkException.BadLength()
        key = if (seed != null) X25519PrivateKeyParameters(seed, 0) else X25519PrivateKeyParameters(random)
    }

    val publicRaw: ByteArray = key.generatePublicKey().encoded

    fun shared(peerRaw: ByteArray): ByteArray {
        if (peerRaw.size != 32) throw LinkException.BadEphemeral()
        val out = ByteArray(32)
        try {
            // Wirft bei Punkten kleiner Ordnung (Ergebnis lauter Nullen).
            key.generateSecret(X25519PublicKeyParameters(peerRaw, 0), out, 0)
        } catch (_: IllegalStateException) {
            out.wipe()
            throw LinkException.BadEphemeral()
        }
        if (out.all { it == 0.toByte() }) throw LinkException.BadEphemeral()
        return out
    }
}

internal fun hkdf(ikm: ByteArray, salt: ByteArray, info: String, length: Int): ByteArray {
    val out = ByteArray(length)
    HKDFBytesGenerator(SHA256Digest()).apply {
        init(HKDFParameters(ikm, salt, info.toByteArray(Charsets.UTF_8)))
        generateBytes(out, 0, length)
    }
    return out
}

internal fun hmacSha256(key: ByteArray, data: ByteArray): ByteArray =
    Mac.getInstance("HmacSHA256").run {
        init(SecretKeySpec(key, "HmacSHA256"))
        doFinal(data)
    }

private fun chacha(encrypt: Boolean, key: ByteArray, nonce: ByteArray, input: ByteArray, aad: ByteArray): ByteArray {
    if (key.size != 32 || nonce.size != 12) throw LinkException.BadLength()
    val cipher = ChaCha20Poly1305()
    cipher.init(encrypt, AEADParameters(KeyParameter(key), TAG_LENGTH * 8, nonce, aad))
    val out = ByteArray(cipher.getOutputSize(input.size))
    val n = cipher.processBytes(input, 0, input.size, out, 0)
    cipher.doFinal(out, n)
    return out
}

/** Liefert Chiffretext ‖ 16-Byte-Tag. */
fun aeadSeal(key: ByteArray, nonce: ByteArray, plaintext: ByteArray, aad: ByteArray): ByteArray =
    chacha(true, key, nonce, plaintext, aad)

/** Gibt Klartext nur nach bestandener Echtheitsprüfung zurück. */
fun aeadOpen(key: ByteArray, nonce: ByteArray, sealed: ByteArray, aad: ByteArray): ByteArray {
    if (sealed.size < TAG_LENGTH) throw LinkException.DecryptFailed()
    return try {
        chacha(false, key, nonce, sealed, aad)
    } catch (_: InvalidCipherTextException) {
        throw LinkException.DecryptFailed()
    }
}

/** 4 Null-Byte ‖ u64 BE. */
internal fun counterNonce(n: Long): ByteArray = ByteBuffer.allocate(12).putInt(0).putLong(n).array()

// ── Sitzung ─────────────────────────────────────────────────────────────────

/**
 * Verschlüsselte Sitzung: je Richtung eigener Schlüssel und Zähler (ab 0), AAD = Transkript.
 * Ein fehlender, doppelter oder vertauschter Rahmen lässt die Entschlüsselung scheitern.
 */
class LinkSession internal constructor(
    private val sendKey: ByteArray,
    private val recvKey: ByteArray,
    private val aad: ByteArray,
) {
    private var sendCounter = 0L
    private var recvCounter = 0L
    private var destroyed = false

    /** Der Zähler steigt vor dem Verschlüsseln: So kann sich keine Nonce wiederholen. */
    @Synchronized
    fun sealBytes(plaintext: ByteArray): String {
        // Nach `destroy` sind die Schlüssel Nullen: Damit darf nie etwas verschlüsselt werden.
        if (destroyed) throw LinkException.Handshake("closed")
        return Base64Url.encode(aeadSeal(sendKey, counterNonce(sendCounter++), plaintext, aad))
    }

    @Synchronized
    fun openBytes(d: String): ByteArray {
        if (destroyed) throw LinkException.Handshake("closed")
        val plain = aeadOpen(recvKey, counterNonce(recvCounter), Base64Url.decode(d), aad)
        recvCounter++
        return plain
    }

    fun seal(value: JsonElement): String = sealBytes(value.encoded().toByteArray(Charsets.UTF_8))
    fun open(d: String): JsonElement = decodeJson(openBytes(d).toString(Charsets.UTF_8))

    /** Überschreibt die Sitzungsschlüssel. Danach verschlüsselt und öffnet diese Sitzung nichts mehr. */
    @Synchronized
    fun destroy() {
        destroyed = true
        sendKey.wipe()
        recvKey.wipe()
    }

    /** Gegenseite derselben Sitzung mit eigenen Kopien der Schlüssel (nur für Tests). */
    internal fun mirrored() = LinkSession(recvKey.copyOf(), sendKey.copyOf(), aad)
}

/** Überschreibt `ikm` (das gemeinsame Geheimnis) nach der Ableitung. */
internal class SessionKeys(ikm: ByteArray, salt: ByteArray, info: String) {
    val deviceToBox: ByteArray
    val boxToDevice: ByteArray

    init {
        val okm = hkdf(ikm, salt, info, 64)
        ikm.wipe()
        deviceToBox = okm.copyOfRange(0, 32)
        boxToDevice = okm.copyOfRange(32, 64)
        okm.wipe()
    }
}

internal fun encodeClear(value: JsonElement): String =
    Base64Url.encode(value.encoded().toByteArray(Charsets.UTF_8))

internal fun decodeClear(d: String): JsonElement =
    decodeJson(Base64Url.decode(d).toString(Charsets.UTF_8))

// ── Relay-Anmeldung, Ticket, Kopplungs-Token ────────────────────────────────

fun relayAuthData(role: String, challenge: String): ByteArray =
    framed(Labels.RELAY_AUTH, role, Base64Url.decode(challenge, 32))

data class VerifiedTicket(val boxId: String, val devId: String)

fun verifyTicket(ticket: JsonElement?, nowSeconds: Long = System.currentTimeMillis() / 1000): VerifiedTicket? {
    if (ticket["v"].long != 1L) return null
    val dev = ticket["dev"].string ?: return null
    val exp = ticket["exp"].long ?: return null
    return try {
        val boxPub = Base64Url.decode(ticket["box"].string ?: return null, 65)
        val sig = Base64Url.decode(ticket["sig"].string ?: return null, 64)
        val boxId = keyId(boxPub)
        if (!verifySignature(boxPub, framed(Labels.TICKET, boxId, dev, exp), sig)) return null
        if (exp <= nowSeconds) null else VerifiedTicket(boxId, dev)
    } catch (_: LinkException) {
        null
    }
}

fun pairRelayToken(secret: ByteArray): ByteArray = hkdf(secret, ByteArray(0), Labels.PAIR_TOKEN, 32)

fun pairTokenHash(token: ByteArray): String = Base64Url.encode(sha256(token))

// ── Handshake gekoppeltes Gerät ─────────────────────────────────────────────

class DeviceHandshake internal constructor(
    private val boxPublicRaw: ByteArray,
    private val signer: LinkSigner,
    seed: ByteArray?,
    nonce: ByteArray?,
) {
    constructor(boxPublicRaw: ByteArray, signer: LinkSigner) : this(boxPublicRaw, signer, null, null)

    class Result(val hs3: JsonObject, val session: LinkSession, val transcript: ByteArray)

    private val eph = Ephemeral(seed)
    private val nonce = nonce ?: randomBytes(16)
    private var done = false

    fun hello(): JsonObject = jsonOf(
        "t" to "hs1", "v" to PROTOCOL_VERSION, "dev" to signer.id,
        "e" to Base64Url.encode(eph.publicRaw), "n" to Base64Url.encode(nonce),
    )

    fun onHs2(msg: JsonElement): Result {
        if (done) throw LinkException.Handshake("state")
        val reply = ServerHello.read(msg, "hs2")
        val th = transcript(
            Labels.HANDSHAKE, PROTOCOL_VERSION, boxPublicRaw, signer.publicRaw,
            eph.publicRaw, nonce, reply.ephemeral, reply.nonce,
        )
        if (!verifySignature(boxPublicRaw, th, reply.signature)) throw LinkException.BoxSignatureInvalid()
        val keys = SessionKeys(eph.shared(reply.ephemeral), th, Labels.HANDSHAKE_KEYS)
        done = true
        val sig = signer.sign(transcript(th, "client"))
        return Result(
            jsonOf("t" to "hs3", "sig" to Base64Url.encode(sig)),
            LinkSession(keys.deviceToBox, keys.boxToDevice, th),
            th,
        )
    }
}

private class ServerHello(val ephemeral: ByteArray, val nonce: ByteArray, val signature: ByteArray) {
    companion object {
        fun read(msg: JsonElement, type: String): ServerHello {
            val e = msg["e"].string
            val n = msg["n"].string
            val s = msg["sig"].string
            if (msg["t"].string != type || e == null || n == null || s == null) {
                throw LinkException.Handshake("unexpected")
            }
            return ServerHello(Base64Url.decode(e, 32), Base64Url.decode(n, 16), Base64Url.decode(s, 64))
        }
    }
}

// ── Kopplung per QR-Geheimnis ───────────────────────────────────────────────

class PairHandshake internal constructor(
    private val boxPublicRaw: ByteArray,
    private val secret: ByteArray,
    private val signer: LinkSigner,
    seed: ByteArray?,
    nonce: ByteArray?,
) {
    constructor(boxPublicRaw: ByteArray, secret: ByteArray, signer: LinkSigner) :
        this(boxPublicRaw, secret, signer, null, null)

    class Result(val session: LinkSession, val p3: JsonObject, val transcript: ByteArray, val code: String)

    private val eph = Ephemeral(seed)
    private val nonce = nonce ?: randomBytes(16)
    private var done = false

    fun hello(): JsonObject = jsonOf(
        "t" to "p1", "v" to PROTOCOL_VERSION,
        "e" to Base64Url.encode(eph.publicRaw), "n" to Base64Url.encode(nonce),
    )

    /** Liefert die Sitzung, den Vergleichscode und `p3` (erste verschlüsselte Nachricht). */
    fun onP2(msg: JsonElement, name: String, model: String): Result {
        if (done) throw LinkException.Handshake("state")
        val reply = ServerHello.read(msg, "p2")
        val th = transcript(
            Labels.PAIR, PROTOCOL_VERSION, boxPublicRaw,
            eph.publicRaw, nonce, reply.ephemeral, reply.nonce,
        )
        if (!verifySignature(boxPublicRaw, th, reply.signature)) throw LinkException.BoxSignatureInvalid()
        val salt = hmacSha256(secret, th)
        val keys = SessionKeys(eph.shared(reply.ephemeral), salt, Labels.PAIR_KEYS)
        salt.wipe()
        done = true
        val sig = signer.sign(transcript(th, "pair-client"))
        val p3 = jsonOf(
            "t" to "p3",
            "pub" to Base64Url.encode(signer.publicRaw),
            "sig" to Base64Url.encode(sig),
            "name" to name.take(64),
            "model" to model.take(64),
        )
        return Result(LinkSession(keys.deviceToBox, keys.boxToDevice, th), p3, th, pairCode(th))
    }
}

/**
 * Vergleichscode der Kopplung (6 Ziffern): App und DVhub-Oberfläche zeigen denselben Code.
 * Stimmt er überein, hat niemand dazwischen gekoppelt.
 */
fun pairCode(transcript: ByteArray): String {
    val h = sha256(framed(Labels.PAIR_CODE, transcript))
    val n = ByteBuffer.wrap(h).int.toLong() and 0xFFFFFFFFL
    return (n % 1_000_000).toString().padStart(6, '0')
}

// ── Briefkasten ─────────────────────────────────────────────────────────────

fun openMailbox(key: ByteArray, devId: String, d: String): JsonElement {
    val buf = Base64Url.decode(d)
    if (buf.size < 12 + TAG_LENGTH) throw LinkException.DecryptFailed()
    val plain = aeadOpen(
        key, buf.copyOfRange(0, 12), buf.copyOfRange(12, buf.size), framed(Labels.MAILBOX, devId),
    )
    return decodeJson(plain.toString(Charsets.UTF_8))
}
