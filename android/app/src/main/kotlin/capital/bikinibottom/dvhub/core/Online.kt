// Online.kt: öffentliche Dienste von dvhub.online (Day-Ahead-Preise, Preisprognose, Nachrichten).
// Direkt per HTTPS, nicht über die Anlage. Es geht nichts Persönliches mit: keine Cookies, keine
// Kennung, keine Anlagendaten. Wie OnlineService.swift.
//
// Markt und Nachrichten holen ihre Daten über eine `OnlineSource`: `LiveOnline` oder `DemoOnline`
// (im Gerät gerechnet, ohne Netz). Ist die Demo gewählt, stellt die App die Quelle um.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.decodeJsonOrNull
import capital.bikinibottom.dvhub.link.encoded
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.demo.DemoMarket
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URI
import java.net.URLEncoder
import java.time.Instant

sealed class OnlineException(message: String) : Exception(message) {
    class Status(val status: Int) : OnlineException("HTTP $status")
    class BadAnswer : OnlineException("bad answer")
}

fun onlineMessage(e: Exception): String = when (e) {
    is OnlineException.Status -> tr("dvhub.online antwortet mit HTTP %@.", e.status)
    is OnlineException.BadAnswer -> tr("Unerwartete Antwort von dvhub.online.")
    else -> tr("dvhub.online ist gerade nicht erreichbar.")
}

/** Woher Markt und Nachrichten ihre Daten bekommen. */
interface OnlineSource {
    /** Unterscheidet die Quellen: Ein Wechsel setzt die Ansichten zurück. */
    val id: String

    /** Letzte gute Antworten auf dem Gerät aufheben und beim Start zeigen. */
    val caches: Boolean

    /** Beispieldaten statt echter Meldungen und Preise. */
    val isSample: Boolean

    /** Wirft `OnlineException` oder `IOException`. */
    suspend fun get(path: String, query: Map<String, String> = emptyMap()): JsonElement
}

/** Ein Abruf ohne Cookies und ohne Kennung, mit Obergrenze für Größe und Dauer. */
suspend fun download(url: String, maxBytes: Int, accept: String): ByteArray = withTimeoutOrNull(30_000) {
    coroutineScope {
        val connection = URI(url).toURL().openConnection() as HttpURLConnection
        val body = async(Dispatchers.IO) {
            try {
                connection.connectTimeout = 15_000
                connection.readTimeout = 15_000
                connection.useCaches = false
                connection.setRequestProperty("Accept", accept)
                connection.setRequestProperty("User-Agent", "DVhub-Android")
                val status = connection.responseCode
                if (status != 200) throw OnlineException.Status(status)
                val out = ByteArrayOutputStream()
                val buffer = ByteArray(16_384)
                connection.inputStream.use { stream ->
                    while (true) {
                        val n = stream.read(buffer)
                        if (n < 0) break
                        if (out.size() + n > maxBytes) throw OnlineException.BadAnswer()
                        out.write(buffer, 0, n)
                    }
                }
                out.toByteArray()
            } finally {
                connection.disconnect()
            }
        }
        try {
            body.await()
        } catch (e: CancellationException) {
            // Das Lesen blockiert: Erst das Trennen beendet es sofort.
            connection.disconnect()
            throw e
        }
    }
} ?: throw IOException("timeout")

/** dvhub.online per HTTPS. */
class LiveOnline(private val base: String = "https://dvhub.online") : OnlineSource {
    override val id = "live"
    override val caches = true
    override val isSample = false

    override suspend fun get(path: String, query: Map<String, String>): JsonElement {
        val parameters = query.entries.joinToString("&") { (k, v) -> "$k=${URLEncoder.encode(v, "UTF-8")}" }
        val url = "$base/$path" + if (parameters.isEmpty()) "" else "?$parameters"
        val text = download(url, MAX_BYTES, "application/json").decodeToString()
        // Eine Fehlerseite ist kein Objekt (der Leser nimmt auch nackten Text an).
        return decodeJsonOrNull(text) as? JsonObject ?: throw OnlineException.BadAnswer()
    }

    private companion object {
        const val MAX_BYTES = 2 * 1024 * 1024
    }
}

/** Dieselben Dienste, im Gerät gerechnet. */
class DemoOnline(private val market: DemoMarket, private val now: () -> Instant) : OnlineSource {
    override val id = "demo"
    override val caches = false
    override val isSample = true

    override suspend fun get(path: String, query: Map<String, String>): JsonElement =
        market.respond(path, query, now()) ?: throw OnlineException.Status(404)
}

/** Letzte gute Antwort je Dienst: Damit zeigt die Ansicht auch ohne Netz etwas, mit Zeitangabe. */
interface OnlineCache {
    fun load(name: String): Pair<JsonElement, Instant>?
    fun save(name: String, value: JsonElement)
}

class FileOnlineCache(private val directory: File) : OnlineCache {
    private fun file(name: String) = File(directory, "online-$name.json")

    override fun load(name: String): Pair<JsonElement, Instant>? = try {
        val file = file(name)
        decodeJsonOrNull(file.readText())?.let { it to Instant.ofEpochMilli(file.lastModified()) }
    } catch (_: IOException) {
        null
    }

    /** Erst daneben schreiben, dann tauschen: Ein Abbruch hinterlässt nie eine halbe Datei. */
    override fun save(name: String, value: JsonElement) {
        val next = File(directory, "online-$name.tmp")
        try {
            next.writeText(value.encoded())
            next.renameTo(file(name))
        } catch (_: IOException) {
            // Ohne Zwischenspeicher geht es auch.
        }
    }
}
