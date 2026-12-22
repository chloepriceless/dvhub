// LateDeliveryTest.kt: Kann nach dem Abbruch noch etwas aus dem Puffer ankommen? Mit echten Sockets.

package capital.bikinibottom.dvhub.link

import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.security.KeyStore
import java.security.MessageDigest
import java.util.Base64
import java.util.concurrent.TimeUnit
import javax.net.ssl.KeyManagerFactory
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.TrustManagerFactory
import javax.net.ssl.X509TrustManager
import kotlin.concurrent.thread

class LateDeliveryTest {
    /** Nimmt die WebSocket-Verbindung an und liest danach nichts mehr, wie bei gestörtem Netz. */
    private class StalledServer(private val tls: SSLContext? = null) : AutoCloseable {
        private val server = ServerSocket().apply {
            receiveBufferSize = 4096
            bind(java.net.InetSocketAddress(InetAddress.getByName("127.0.0.1"), 0))
        }
        private val accepted = java.util.concurrent.CompletableFuture<Socket>()
        val url = "${if (tls == null) "ws" else "wss"}://127.0.0.1:${server.localPort}/v1/ws"

        init {
            thread(isDaemon = true) {
                val raw = server.accept()
                // TLS nur für den Aufbau; danach zählen die verschlüsselten Bytes auf dem Socket.
                val s = if (tls == null) raw else
                    (tls.socketFactory.createSocket(raw, null, server.localPort, false) as SSLSocket)
                        .apply { useClientMode = false }
                val input = s.getInputStream()
                val head = StringBuilder()
                while (!head.endsWith("\r\n\r\n")) head.append(input.read().toChar())
                val key = Regex("(?i)sec-websocket-key: *(\\S+)").find(head)!!.groupValues[1]
                val accept = Base64.getEncoder().encodeToString(
                    MessageDigest.getInstance("SHA-1")
                        .digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").toByteArray()),
                )
                s.getOutputStream().write(
                    ("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n" +
                        "Sec-WebSocket-Accept: $accept\r\n\r\n").toByteArray(),
                )
                s.getOutputStream().flush()
                accepted.complete(raw)
            }
        }

        fun connected() {
            accepted.get(5, TimeUnit.SECONDS)
        }

        /** Was schon im Empfangspuffer der Gegenseite liegt: angekommen, nicht nachträglich. */
        fun alreadyArrived(): Int = accepted.get(5, TimeUnit.SECONDS).getInputStream().available()

        /** Das Netz „kommt zurück“: alles lesen, was jetzt noch ankommt. */
        fun readEverything(): Long {
            val s = accepted.get(5, TimeUnit.SECONDS)
            s.soTimeout = 3_000
            val buffer = ByteArray(65_536)
            var total = 0L
            try {
                while (true) {
                    val n = s.getInputStream().read(buffer)
                    if (n < 0) break
                    total += n
                }
            } catch (_: IOException) {
                // Frist oder zurückgesetzte Verbindung: mehr kommt nicht.
            }
            return total
        }

        override fun close() {
            accepted.getNow(null)?.close()
            server.close()
        }
    }

    private fun nothingArrivesLate(server: StalledServer, socket: LinkSocket) {
        server.connected()
        val frame = "x".repeat(200_000)
        repeat(FRAMES) { socket.send(frame) }
        // Warten, bis der Empfangspuffer voll ist und der Rest beim Absender festhängt.
        var arrived = -1
        while (server.alreadyArrived() != arrived) {
            arrived = server.alreadyArrived()
            Thread.sleep(300)
        }
        assertTrue("Der Rest hängt noch beim Absender ($arrived)", arrived in 1 until frame.length * FRAMES / 2)
        socket.abort()
        Thread.sleep(500)
        val total = server.readEverything()
        assertTrue("vorher angekommen $arrived, insgesamt $total Byte", total <= arrived)
    }

    @Test
    fun nothingBufferedArrivesAfterAnAbort() = StalledServer().use { server ->
        nothingArrivesLate(server, OkHttpLinkSocket(server.url, 2_000))
    }

    /** Wie beim Relay: TLS liegt über demselben Socket, also muss dasselbe gelten. */
    @Test
    fun nothingBufferedArrivesAfterAnAbortOverTls() {
        val keys = throwawayCertificate()
        val trust = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm()).run {
            init(KeyStore.getInstance("PKCS12").apply {
                load(null, null)
                setCertificateEntry("test", keys.getCertificate("test"))
            })
            trustManagers.first() as X509TrustManager
        }
        val serverContext = SSLContext.getInstance("TLS").apply {
            val manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm())
            manager.init(keys, PASSWORD.toCharArray())
            init(manager.keyManagers, null, null)
        }
        val client = SSLContext.getInstance("TLS").apply { init(null, arrayOf(trust), null) }
        StalledServer(serverContext).use { server ->
            val socket = OkHttpLinkSocket(server.url, 5_000) { sslSocketFactory(client.socketFactory, trust) }
            nothingArrivesLate(server, socket)
        }
    }

    /** Nur für diesen Test, einen Tag gültig, danach gelöscht. */
    private fun throwawayCertificate(): KeyStore {
        val file = File.createTempFile("dvhub-test", ".p12").apply { delete() }
        try {
            val keytool = File(System.getProperty("java.home"), "bin/keytool").path
            val exit = ProcessBuilder(
                keytool, "-genkeypair", "-alias", "test", "-keyalg", "EC", "-groupname", "secp256r1",
                "-dname", "CN=127.0.0.1", "-ext", "san=ip:127.0.0.1", "-validity", "1",
                "-storetype", "PKCS12", "-keystore", file.path, "-storepass", PASSWORD,
            ).redirectErrorStream(true).start().also { it.inputStream.readAllBytes() }.waitFor()
            check(exit == 0) { "keytool: $exit" }
            return KeyStore.getInstance("PKCS12").apply { file.inputStream().use { load(it, PASSWORD.toCharArray()) } }
        } finally {
            file.delete()
        }
    }

    private companion object {
        const val FRAMES = 40
        const val PASSWORD = "nur-fuer-den-test"
    }
}
