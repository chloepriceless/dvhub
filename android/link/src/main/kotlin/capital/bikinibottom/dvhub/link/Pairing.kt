// Pairing.kt: QR-Inhalt lesen, Zugangsdaten, Kopplung.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.net.URLDecoder
import java.time.Instant

const val PAIR_PREFIX = "dvhub://pair?"
const val LAN_PATH = "/api/mobile-link/ws"

/**
 * Inhalt des Kopplungs-QR-Codes (dvhub/services/mobile-link/qr.js), kodiert wie
 * URLSearchParams. Enthält das Kopplungsgeheimnis: nie protokollieren.
 */
class PairPayload private constructor(
    val boxPublicRaw: ByteArray,
    internal val secret: ByteArray,
    val name: String,
    val lan: List<String>,
    val relay: String?,
    val expires: Instant,
) {
    val boxId: String get() = keyId(boxPublicRaw)

    override fun toString() = "PairPayload($boxId)"

    /** Überschreibt das Kopplungsgeheimnis. Danach lässt sich damit nicht mehr koppeln. */
    fun destroy() = secret.wipe()

    companion object {
        fun parse(text: String): PairPayload {
            val trimmed = text.trim()
            if (!trimmed.startsWith(PAIR_PREFIX)) throw LinkException.NotAPairingCode()
            val q = searchParams(trimmed.removePrefix(PAIR_PREFIX))
            if (q["v"] != PROTOCOL_VERSION.toString()) throw LinkException.VersionUnsupported()
            return PairPayload(
                boxPublicRaw = Base64Url.decode(q["b"].orEmpty(), 65),
                secret = Base64Url.decode(q["s"].orEmpty(), 32),
                name = q["n"].orEmpty(),
                lan = q["l"].orEmpty().split(",").filter(::validHost).map { "ws://$it$LAN_PATH" },
                relay = q["r"]?.takeIf(::isSocketUrl),
                expires = Instant.ofEpochSecond(q["e"]?.toLongOrNull()?.coerceIn(0, 253_402_300_799) ?: 0),
            )
        }

        /** Wie URLSearchParams: Paare an `&`, Schlüssel/Wert am ersten `=`; der erste Wert gilt. */
        internal fun searchParams(query: String): Map<String, String> {
            val out = LinkedHashMap<String, String>()
            for (pair in query.split("&")) {
                if (pair.isEmpty()) continue
                val key = decodePart(pair.substringBefore("="))
                if (key !in out) out[key] = decodePart(pair.substringAfter("=", ""))
            }
            return out
        }

        private fun decodePart(s: String): String = try {
            URLDecoder.decode(s, "UTF-8")
        } catch (_: IllegalArgumentException) {
            s.replace('+', ' ')
        }

        private val host = Regex("""[A-Za-z0-9.\-\[\]:]{1,255}""")

        internal fun validHost(h: String): Boolean = host.matches(h)
    }
}

internal fun isSocketUrl(url: String): Boolean = url.startsWith("wss://") || url.startsWith("ws://")

/** `DEMO`: die eingebaute Beispielanlage, kein Netz und kein Relay (demo/DemoConnection.kt). */
data class LinkRoute(val url: String, val kind: Kind) {
    enum class Kind { LAN, RELAY, DEMO }
}

/**
 * Dauerhafte Zugangsdaten zu einer Anlage. Auf dem Gerät nur verschlüsselt gespeichert
 * (Modul :shared, CredentialStore). `toString` verrät weder Ticket noch Briefkasten-Schlüssel.
 */
data class LinkCredentials(
    val boxPub: String,
    val boxId: String,
    val boxName: String,
    val devId: String,
    val name: String,
    val perms: List<String>,
    val ticket: JsonElement,
    val mailboxKey: String,
    val relay: String?,
    val lan: List<String>,
    /** Alias des Geräteschlüssels im Android Keystore. */
    val keyRef: String? = null,
) {
    val id: String get() = boxId
    val canControl: Boolean get() = "control" in perms

    /** Wege in der Reihenfolge: Heimnetz zuerst, dann Relay. */
    val routes: List<LinkRoute>
        get() = lan.map { LinkRoute(it, LinkRoute.Kind.LAN) } +
            listOfNotNull(relay?.let { LinkRoute(it, LinkRoute.Kind.RELAY) })

    override fun toString() = "LinkCredentials($boxId)"

    /**
     * Übernimmt Rechte (auch eine leere Liste bzw. Herabstufung), Anlagennamen, Relay-Adresse
     * und Ticket aus der Begrüßung der Box. Gleich geblieben → dasselbe Objekt (`==`).
     */
    fun applying(welcome: JsonElement): LinkCredentials {
        val relayField = welcome["relay"]
        return copy(
            perms = welcome["perms"].array?.mapNotNull { it.string } ?: perms,
            boxName = welcome["box"]["name"].string?.takeIf { it.isNotEmpty() } ?: boxName,
            // null = Relay in DVhub ausgeschaltet; sonst nur ws(s)-Adressen übernehmen.
            relay = when {
                relayField.isNull -> null
                else -> relayField.string?.takeIf(::isSocketUrl) ?: relay
            },
            ticket = welcome["ticket"]?.takeIf { it.present } ?: ticket,
        )
    }

    fun toJson(): JsonObject = jsonOf(
        "v" to 1, "boxPub" to boxPub, "boxId" to boxId, "boxName" to boxName, "devId" to devId,
        "name" to name, "perms" to perms, "ticket" to ticket, "mailboxKey" to mailboxKey,
        "relay" to relay, "lan" to lan, "keyRef" to keyRef,
    )

    companion object {
        fun fromJson(v: JsonElement): LinkCredentials? {
            return LinkCredentials(
                boxPub = v["boxPub"].string ?: return null,
                boxId = v["boxId"].string ?: return null,
                boxName = v["boxName"].string.orEmpty(),
                devId = v["devId"].string ?: return null,
                name = v["name"].string.orEmpty(),
                perms = v["perms"].array.orEmpty().mapNotNull { it.string },
                ticket = v["ticket"] ?: return null,
                mailboxKey = v["mailboxKey"].string ?: return null,
                relay = v["relay"].string,
                lan = v["lan"].array.orEmpty().mapNotNull { it.string },
                keyRef = v["keyRef"].string,
            )
        }
    }
}

/**
 * Koppeln: verbindet sich mit dem QR-Geheimnis, wartet auf die Freigabe in DVhub und liefert
 * die Zugangsdaten. `onWait` meldet „wartet auf Freigabe“ mit dem Vergleichscode.
 */
suspend fun pairDevice(
    payload: PairPayload,
    signer: LinkSigner,
    name: String,
    model: String,
    url: String? = null,
    connectTimeoutMs: Long = 4_000,
    waitTimeoutMs: Long = 300_000,
    socketFactory: SocketFactory = OkHttpLinkSocket.Factory,
    onWait: (code: String) -> Unit = {},
): LinkCredentials {
    val candidates = if (url != null) listOf(url) else payload.lan + listOfNotNull(payload.relay)
    val token = Base64Url.encode(pairRelayToken(payload.secret))

    var lastError: Exception = LinkException.NoRoute()
    for (target in candidates) {
        var channel: RelayChannel? = null
        var session: LinkSession? = null
        try {
            // Bis die Box sich mit dem Schlüssel aus dem QR-Code ausgewiesen hat (p2), ist jeder
            // Fehler ein Grund, den nächsten Weg zu versuchen: Im Heimnetz kann unter der Adresse
            // auch etwas anderes antworten. Erst danach ist der QR-Code bei der Box verbraucht.
            val opened: PairHandshake.Result
            val ch: RelayChannel
            try {
                ch = RelayChannel(socketFactory.open(target, connectTimeoutMs))
                channel = ch
                opened = ch.openPairing(payload, token, signer, name, model, connectTimeoutMs)
                session = opened.session
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                lastError = e
                continue
            }
            return ch.awaitApproval(payload, opened, signer, name, waitTimeoutMs, onWait)
        } finally {
            session?.destroy()
            channel?.close()
        }
    }
    throw lastError
}

private suspend fun RelayChannel.openPairing(
    payload: PairPayload,
    token: String,
    signer: LinkSigner,
    name: String,
    model: String,
    connectTimeoutMs: Long,
): PairHandshake.Result {
    next("challenge", connectTimeoutMs)
    send(jsonOf("t" to "auth", "role" to "pair", "box" to payload.boxId, "token" to token))
    next("ok", 10_000)
    val hs = PairHandshake(payload.boxPublicRaw, payload.secret, signer)
    send(jsonOf("t" to "data", "d" to encodeClear(hs.hello())))
    val p2 = next("data", 15_000)["d"].string ?: throw LinkException.ProtocolError("p2")
    val result = hs.onP2(decodeClear(p2), name, model)
    send(jsonOf("t" to "data", "d" to result.session.seal(result.p3)))
    return result
}

private suspend fun RelayChannel.awaitApproval(
    payload: PairPayload,
    opened: PairHandshake.Result,
    signer: LinkSigner,
    name: String,
    waitTimeoutMs: Long,
    onWait: (String) -> Unit,
): LinkCredentials = withTimeoutOrNull(waitTimeoutMs) {
    while (true) {
        val d = next("data", waitTimeoutMs)["d"].string ?: continue
        val msg = opened.session.open(d)
        when (msg["t"].string) {
            "p_wait" -> onWait(opened.code)
            "p_denied" -> throw LinkException.PairingDenied()
            "p_ok" -> return@withTimeoutOrNull acceptPairing(payload, msg, signer, name)
        }
    }
    @Suppress("UNREACHABLE_CODE")
    null
} ?: throw LinkException.Timeout()

private fun acceptPairing(
    payload: PairPayload,
    msg: JsonElement,
    signer: LinkSigner,
    name: String,
): LinkCredentials {
    val dev = msg["dev"].string
    val ticket = msg["ticket"]
    val mailboxKey = msg["mailboxKey"].string
    if (dev == null || ticket == null || mailboxKey == null) throw LinkException.ProtocolError("p_ok")
    if (dev != signer.id) throw LinkException.ProtocolError("dev_mismatch")
    return LinkCredentials(
        boxPub = Base64Url.encode(payload.boxPublicRaw),
        boxId = payload.boxId,
        boxName = msg["box"]["name"].string ?: payload.name,
        devId = dev,
        name = msg["name"].string ?: name,
        perms = msg["perms"].array.orEmpty().mapNotNull { it.string },
        ticket = ticket,
        mailboxKey = mailboxKey,
        relay = msg["relay"].string ?: payload.relay,
        lan = payload.lan,
    )
}
