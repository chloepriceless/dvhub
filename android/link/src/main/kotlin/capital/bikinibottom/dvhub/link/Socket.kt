// Socket.kt: WebSocket zum Relay bzw. zum eingebetteten Relay der Box.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.trySendBlocking
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement
import okhttp3.Dns
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import java.io.IOException
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.util.concurrent.TimeUnit

interface LinkSocket {
    /** Reiht einen Textrahmen ein; die Rahmen gehen in Aufrufreihenfolge hinaus. */
    fun send(text: String)

    /** Nächster Textrahmen. Nach dem Schließen wirft es `LinkException.Closed`. */
    suspend fun receive(): String

    fun close(code: Int = 1000, reason: String = "")

    /**
     * Sofort trennen und Gepuffertes verwerfen, in der Bibliothek und im Betriebssystem. `close`
     * schickt dagegen alles Eingereihte noch ab, bei gestörtem Netz auch Minuten später.
     */
    fun abort()

    /**
     * Solange ein Schaltbefehl unbeantwortet ist: Auch wenn die Verbindung von selbst endet (Netz
     * weg, Ping ohne Antwort), wird Gepuffertes verworfen statt später zugestellt.
     */
    fun discardOnClose(discard: Boolean) = Unit
}

fun interface SocketFactory {
    fun open(url: String, connectTimeoutMs: Long): LinkSocket
}

/**
 * Unverschlüsseltes ws:// ist nur im Heimnetz erlaubt. Auch dort sind die Anlagendaten Ende zu
 * Ende verschlüsselt. Geprüft wird am Socket die Adresse, zu der wirklich verbunden wird. Damit
 * ist egal, wie das Ziel geschrieben ist (Name, 8.8.8.8, 134744072, 8.8.2056 …). Android kann
 * das nicht selbst, weil die Network Security Config keine Adressbereiche kennt.
 */
internal object LocalNetwork {
    fun isLocal(address: InetAddress): Boolean {
        if (address.isLoopbackAddress || address.isLinkLocalAddress || address.isSiteLocalAddress) return true
        val b = address.address
        return when (address) {
            // 100.64.0.0/10: private Netze über VPN (z. B. Tailscale)
            is Inet4Address -> b[0] == 100.toByte() && (b[1].toInt() and 0xC0) == 64
            // fc00::/7: eindeutige lokale Adressen
            is Inet6Address -> (b[0].toInt() and 0xFE) == 0xFC
            else -> false
        }
    }

    class Blocked : IOException()

    /** Hat ein Name Adressen im Heimnetz, werden nur diese versucht. Die Sperre selbst ist `Sockets`. */
    class LocalFirstDns(private val system: Dns = Dns.SYSTEM) : Dns {
        override fun lookup(hostname: String): List<InetAddress> {
            val all = system.lookup(hostname)
            return all.filter(::isLocal).ifEmpty { all }
        }
    }

    /** Sockets, die sich nur mit Adressen im Heimnetz verbinden. */
    class LocalSockets : DiscardingSockets() {
        override fun mayConnect(endpoint: SocketAddress?): Boolean {
            val address = (endpoint as? InetSocketAddress)?.address
            return address != null && isLocal(address)
        }
    }

    /**
     * Sockets einer Verbindung, die auf Wunsch beim Schließen verwerfen, was noch nicht
     * übertragen ist (SO_LINGER 0). Sonst schickt das Betriebssystem einen Befehl nach, wenn das
     * Netz wiederkommt. Normalerweise ist das aus. Gilt auch unter TLS.
     */
    open class DiscardingSockets : javax.net.SocketFactory() {
        private val sockets = ArrayList<Socket>()
        private var discard = false

        protected open fun mayConnect(endpoint: SocketAddress?) = true

        @Synchronized
        fun discardOnClose(discard: Boolean) {
            this.discard = discard
            sockets.removeAll { it.isClosed }
            sockets.forEach(::apply)
        }

        private fun apply(socket: Socket) = try {
            if (discard) socket.setSoLinger(true, 0) else socket.setSoLinger(false, 0)
        } catch (_: SocketException) {
            // Inzwischen geschlossen.
        }

        @Synchronized
        private fun track(socket: Socket) {
            sockets += socket
            if (discard) apply(socket)
        }

        private inner class DiscardingSocket : Socket() {
            override fun connect(endpoint: SocketAddress?, timeout: Int) {
                if (!mayConnect(endpoint)) throw Blocked()
                super.connect(endpoint, timeout)
                track(this)
            }

            override fun connect(endpoint: SocketAddress?) = connect(endpoint, 0)
        }

        override fun createSocket(): Socket = DiscardingSocket()

        // OkHttp nutzt nur `createSocket()`. Die übrigen Varianten verbinden sofort und bleiben zu.
        override fun createSocket(host: String?, port: Int) = throw Blocked()
        override fun createSocket(host: String?, port: Int, local: InetAddress?, localPort: Int) = throw Blocked()
        override fun createSocket(host: InetAddress?, port: Int) = throw Blocked()
        override fun createSocket(host: InetAddress?, port: Int, local: InetAddress?, localPort: Int) = throw Blocked()
    }
}

/**
 * Lässt nur Adressen zu, die jede Netzwerkbibliothek gleich liest, geprüft am Text vor jeder
 * Umwandlung. Das ergänzt die Sperre am Socket, sie entscheidet weiterhin.
 */
internal object SocketUrl {
    private val url = Regex("""wss?://(?:\[([0-9A-Fa-f:.]+)]|([A-Za-z0-9._-]+))(?::\d{1,5})?(?:/[!-~]*)?""")
    private val ipv4 = Regex("""(0|[1-9]\d{0,2})(\.(0|[1-9]\d{0,2})){3}""")
    private val numberLike = Regex("""\d+|0[xX][0-9A-Fa-f]*""")

    /** Kein Benutzerteil, Rückstrich, Prozent- oder Unicode-Zeichen im Host; Zahlen nur als a.b.c.d. */
    fun isUnambiguous(text: String): Boolean {
        val match = url.matchEntire(text) ?: return false
        if ('\\' in text) return false
        // IPv6 prüft OkHttp streng und der Socket die Adresse.
        val host = match.groups[2]?.value ?: return true
        if (host.endsWith(".")) return false
        // Endet der Name auf eine Zahl, lesen ihn Bibliotheken als IPv4 (hex, oktal, gekürzt).
        val labels = host.split(".")
        if (!numberLike.matches(labels.last())) return labels.none { it.isEmpty() }
        return ipv4.matches(host) && labels.all { it.toInt() <= 255 }
    }
}

class OkHttpLinkSocket internal constructor(
    url: String,
    connectTimeoutMs: Long,
    /** Nur für Tests (z. B. eigenes Zertifikat). */
    configure: OkHttpClient.Builder.() -> Unit = {},
) : LinkSocket {
    private val sockets: LocalNetwork.DiscardingSockets

    /** Begrenzt: Ist die App langsam, bremst das den Empfang, statt Speicher zu füllen. */
    private val incoming = Channel<String>(64)
    private val socket: WebSocket

    init {
        if (url.startsWith("ws:") && !SocketUrl.isUnambiguous(url)) throw LinkException.CleartextBlocked()
        val request = try {
            Request.Builder().url(url).build()
        } catch (_: IllegalArgumentException) {
            throw LinkException.NoRoute()
        }
        val secure = request.url.isHttps
        sockets = if (secure) LocalNetwork.DiscardingSockets() else LocalNetwork.LocalSockets()
        val client = if (secure) shared else cleartext
        socket = client.newBuilder()
            .connectTimeout(connectTimeoutMs, TimeUnit.MILLISECONDS)
            .socketFactory(sockets)
            .apply(configure)
            .build()
            .newWebSocket(request, Listener())
    }

    private inner class Listener : WebSocketListener() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            if (text.length > MAX_FRAME) {
                incoming.close(LinkException.ProtocolError("frame_too_large"))
                webSocket.cancel()
            } else {
                incoming.trySendBlocking(text)
            }
        }

        override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
            incoming.close(LinkException.ProtocolError("binary_frame"))
            webSocket.cancel()
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            incoming.close(LinkException.Closed(code, reason))
            webSocket.close(1000, null)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
            // Keine Details nach außen: Die Ursache kann Adressen enthalten.
            incoming.close(if (t is LocalNetwork.Blocked) LinkException.CleartextBlocked() else LinkException.NetworkUnavailable())
        }
    }

    override fun send(text: String) {
        if (!socket.send(text)) throw LinkException.Closed(1006, "")
    }

    override suspend fun receive(): String = incoming.receive()

    override fun close(code: Int, reason: String) {
        incoming.close(LinkException.Closed(code, reason))
        // Wartet der Empfang gerade auf Platz, gibt das Abholen ihn frei.
        while (incoming.tryReceive().isSuccess) Unit
        if (!socket.close(code, reason)) socket.cancel()
    }

    override fun discardOnClose(discard: Boolean) = sockets.discardOnClose(discard)

    override fun abort() {
        sockets.discardOnClose(true)
        incoming.close(LinkException.Closed(1006, ""))
        while (incoming.tryReceive().isSuccess) Unit
        socket.cancel()
    }

    companion object {
        val Factory = SocketFactory { url, timeout -> OkHttpLinkSocket(url, timeout) }

        /** Wie auf dem iPhone. Das Relay schickt höchstens 1 MiB je Rahmen. */
        private const val MAX_FRAME = 2 * 1024 * 1024

        private val shared: OkHttpClient by lazy {
            OkHttpClient.Builder()
                // Umleitungen gibt es im Protokoll nicht.
                .followRedirects(false)
                .followSslRedirects(false)
                .readTimeout(15, TimeUnit.SECONDS)
                // Erkennt tote Verbindungen (WLAN weg, Mobilfunk gewechselt).
                .pingInterval(20, TimeUnit.SECONDS)
                .build()
        }

        /** Ohne Proxy: Sonst wäre das Ziel des Sockets der Proxy und nicht die Anlage. */
        private val cleartext: OkHttpClient by lazy {
            shared.newBuilder()
                .proxy(Proxy.NO_PROXY)
                .dns(LocalNetwork.LocalFirstDns())
                .build()
        }
    }
}

/**
 * JSON-Nachrichten über einem Socket, mit Warten auf einen bestimmten Typ. Nur für den
 * sequenziellen Teil (Anmeldung, Kopplung); danach liest `DeviceConnection` selbst.
 */
internal class RelayChannel(val socket: LinkSocket) {
    fun send(value: JsonElement) = socket.send(value.encoded())

    suspend fun next(type: String, timeoutMs: Long): JsonElement = withLinkTimeout(timeoutMs) {
        var found: JsonElement? = null
        while (found == null) {
            val msg = decodeJsonOrNull(socket.receive()) ?: continue
            when (msg["t"].string) {
                type -> found = msg
                "error" -> if (msg["e"].string == "box_offline") throw LinkException.BoxOffline()
            }
        }
        found
    }

    fun close() = socket.close(1000, "bye")
}

/**
 * Frist als `LinkException.Timeout`. `withTimeoutOrNull` fängt nur die eigene Frist ab;
 * Abbruch und Fristen des Aufrufers laufen unverändert weiter.
 */
internal suspend fun <T : Any> withLinkTimeout(timeoutMs: Long, block: suspend () -> T): T =
    withTimeoutOrNull(timeoutMs) { block() } ?: throw LinkException.Timeout()
