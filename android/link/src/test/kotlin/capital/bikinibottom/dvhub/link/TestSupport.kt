// TestSupport.kt: Prüfwerte, Schlüssel und eine Gegenstelle nach Skript für Tests ohne Netz.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.channels.Channel
import kotlinx.serialization.json.JsonElement
import org.junit.Assert.fail
import java.io.File
import java.math.BigInteger
import java.security.KeyFactory
import java.security.spec.ECPrivateKeySpec
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger

fun String.unhex(): ByteArray = chunked(2).map { it.toInt(16).toByte() }.toByteArray()
fun ByteArray.hex(): String = joinToString("") { "%02x".format(it) }
fun bytes(size: Int, value: Int): ByteArray = ByteArray(size) { value.toByte() }

inline fun <reified T : Throwable> assertFails(block: () -> Unit): T {
    try {
        block()
    } catch (e: Throwable) {
        if (e is T) return e
        throw AssertionError("Erwartet ${T::class.simpleName}, bekommen ${e::class.simpleName}: ${e.message}", e)
    }
    fail("Erwartet ${T::class.simpleName}, aber es kam kein Fehler")
    throw IllegalStateException()
}

/** Prüfwerte aus dem Node-Code (scripts/mobile-link-vectors.mjs). */
object Vectors {
    val all: JsonElement = decodeJson(File(System.getProperty("dvhub.vectors")).readText())
    val keys get() = all["keys"]
    val boxPub get() = b64(keys["boxPub"])
    val devPub get() = b64(keys["devPub"])

    fun b64(v: JsonElement?): ByteArray = Base64Url.decode(v.string!!)

    fun signer(scalar: JsonElement?, public: ByteArray): SoftwareSigner {
        val spec = ECPrivateKeySpec(BigInteger(1, b64(scalar)), P256.spec)
        return SoftwareSigner(KeyFactory.getInstance("EC").generatePrivate(spec), P256.publicKey(public))
    }

    fun box() = signer(keys["boxPrivateRaw"], boxPub)
    fun dev() = signer(keys["devPrivateRaw"], devPub)
}

class FakeSocket(vararg initial: JsonElement) : LinkSocket {
    private val inbox = Channel<String>(Channel.UNLIMITED)
    private val closes = AtomicInteger()
    val sent = CopyOnWriteArrayList<JsonElement>()
    val closeCount get() = closes.get()

    @Volatile
    var aborted = false
    val discards = CopyOnWriteArrayList<Boolean>()

    /** Antworten auf eine gesendete Nachricht. */
    var onSend: (JsonElement) -> List<JsonElement> = { emptyList() }

    init {
        initial.forEach(::push)
    }

    fun push(v: JsonElement) {
        inbox.trySend(v.encoded())
    }

    fun remoteClose(code: Int = 4000, reason: String = "") {
        inbox.close(LinkException.Closed(code, reason))
    }

    override fun send(text: String) {
        val v = decodeJson(text)
        sent += v
        onSend(v).forEach(::push)
    }

    override suspend fun receive(): String = inbox.receive()

    override fun discardOnClose(discard: Boolean) {
        discards += discard
    }

    override fun abort() {
        aborted = true
        close(1006, "")
    }

    override fun close(code: Int, reason: String) {
        closes.incrementAndGet()
        remoteClose(code, reason)
    }
}

object Fixtures {
    val challenge = jsonOf("t" to "challenge", "n" to Base64Url.encode(bytes(32, 7)), "relay" to "fake", "v" to 1)
    val relayRoute = LinkRoute("ws://relay.invalid/v1/ws", LinkRoute.Kind.RELAY)
    val mailboxKey: ByteArray = bytes(32, 9)

    fun ok(boxOnline: Boolean) = jsonOf("t" to "ok", "role" to "device", "boxOnline" to boxOnline)

    fun credentials(
        box: LinkSigner,
        dev: LinkSigner,
        lan: List<String> = emptyList(),
        relay: String? = relayRoute.url,
        perms: List<String> = listOf("read"),
    ) = LinkCredentials(
        boxPub = Base64Url.encode(box.publicRaw), boxId = box.id, boxName = "Test", devId = dev.id,
        name = "Gerät", perms = perms, ticket = jsonOf("v" to 1),
        mailboxKey = Base64Url.encode(mailboxKey), relay = relay, lan = lan,
    )

    fun sealMailbox(devId: String, value: JsonElement): String {
        val nonce = randomBytes(12)
        val sealed = aeadSeal(
            mailboxKey, nonce, value.encoded().toByteArray(), framed(Labels.MAILBOX, devId),
        )
        return Base64Url.encode(nonce + sealed)
    }
}

/**
 * Box-Seite für Verhaltenstests (Spiegel von createBoxHandshake in crypto.js). Dass das
 * Protokoll stimmt, belegen VectorTest und InteropTest mit dem echten Node-Code, nicht sie.
 */
class FakeBox(private val box: LinkSigner, private val dev: LinkSigner, private val signAs: LinkSigner = box) {
    val sessions = CopyOnWriteArrayList<LinkSession>()
    val requests = CopyOnWriteArrayList<JsonElement>()
    var onRequest: (JsonElement) -> JsonElement? = {
        jsonOf("t" to "res", "id" to it["id"], "s" to 200, "b" to jsonOf("ok" to true))
    }
    var welcome: JsonElement = jsonOf("t" to "welcome", "perms" to listOf("read"), "ticket" to jsonOf("v" to 2))
    private var waitingForHs3: Pair<SessionKeys, ByteArray>? = null

    fun data(v: JsonElement) = jsonOf("t" to "data", "d" to sessions.last().seal(v))

    fun answer(msg: JsonElement): List<JsonElement> {
        if (msg["t"].string != "data") return emptyList()
        val d = msg["d"].string!!
        val clear = runCatching { decodeClear(d) }.getOrNull()
        return when (clear["t"].string) {
            "hs1" -> {
                val eph = Ephemeral()
                val nonce = randomBytes(16)
                val eD = Base64Url.decode(clear["e"].string!!, 32)
                val nD = Base64Url.decode(clear["n"].string!!, 16)
                val th = transcript(
                    Labels.HANDSHAKE, PROTOCOL_VERSION, box.publicRaw, dev.publicRaw, eD, nD, eph.publicRaw, nonce,
                )
                waitingForHs3 = SessionKeys(eph.shared(eD), th, Labels.HANDSHAKE_KEYS) to th
                val hs2 = jsonOf(
                    "t" to "hs2", "e" to Base64Url.encode(eph.publicRaw), "n" to Base64Url.encode(nonce),
                    "sig" to Base64Url.encode(signAs.sign(th)),
                )
                listOf(jsonOf("t" to "data", "d" to encodeClear(hs2)))
            }
            "hs3" -> {
                val (keys, th) = waitingForHs3!!
                check(verifySignature(dev.publicRaw, transcript(th, "client"), Base64Url.decode(clear["sig"].string!!)))
                sessions += LinkSession(keys.boxToDevice, keys.deviceToBox, th)
                listOf(data(welcome))
            }
            else -> {
                val request = sessions.last().open(d)
                if (request["t"].string != "req") return emptyList()
                requests += request
                listOfNotNull(onRequest(request)).map(::data)
            }
        }
    }
}
