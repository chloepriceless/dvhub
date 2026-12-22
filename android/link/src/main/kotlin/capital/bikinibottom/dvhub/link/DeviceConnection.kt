// DeviceConnection.kt: Verbindung eines gekoppelten Geräts zur Box.
//
// Ablauf wie dvhub/services/mobile-link/client.js: Relay-Anmeldung mit Ticket und
// Gerätesignatur, Handshake hs1/hs2/hs3, danach verschlüsselte Nachrichten. Ist die Box beim
// Verbinden nicht da, bleibt die Verbindung offen (Briefkasten abholbar). Meldet das Relay
// `box_online`, folgt der Handshake automatisch.
//
// Der gesamte Zustand gehört `confined`, wo immer nur eine Aufgabe zugleich läuft (wie der
// Swift-Actor). Versiegeln und Einreihen geschehen dort ohne Unterbrechung. So gehen die
// Rahmen genau in Zählerreihenfolge hinaus.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import java.time.Instant

class DeviceConnection private constructor(
    private val channel: RelayChannel,
    override val route: LinkRoute,
    private val credentials: LinkCredentials,
    private val signer: LinkSigner,
) : PlantConnection {
    private val confined = Dispatchers.IO.limitedParallelism(1)
    private val scope = CoroutineScope(SupervisorJob() + confined)
    private val sink = Channel<LinkEvent>(64, BufferOverflow.DROP_OLDEST)
    private val boxPublicRaw = Base64Url.decode(credentials.boxPub, 65)

    private var handshake: DeviceHandshake? = null
    private var session: LinkSession? = null
    private var welcome: JsonElement? = null
    private var ready: CompletableDeferred<JsonElement>? = null
    private var mailbox: CompletableDeferred<JsonElement>? = null
    private val pending = HashMap<String, CompletableDeferred<LinkResponse>>()
    private var nextId = 1L
    private var isClosed = false

    /** Kennungen übergebener Schaltbefehle ohne Antwort. Nur solange wird hart getrennt. */
    private val unanswered = HashSet<String>()

    /** Es geht nichts mehr hinaus, nur offene Antworten kommen noch an. */
    private var quiet = false

    override val events: Flow<LinkEvent> = sink.receiveAsFlow()

    override suspend fun isSessionReady(): Boolean = withContext(confined) { sessionReady }

    private val sessionReady get() = session != null && welcome != null

    /** Rechte laut Begrüßung; null, wenn die Box das Feld nicht mitschickt. */
    suspend fun welcomePerms(): List<String>? =
        withContext(confined) { welcome["perms"].array?.mapNotNull { it.string } }

    /** Zugangsdaten mit dem, was die verschlüsselte Begrüßung erneuert hat. Null ohne Sitzung. */
    suspend fun renewedCredentials(): LinkCredentials? =
        withContext(confined) { welcome?.takeIf { sessionReady }?.let(credentials::applying) }

    suspend fun welcomeBoxName(): String? = withContext(confined) { welcome["box"]["name"].string }

    private fun startLoops(pingMs: Long) {
        scope.launch {
            while (isActive) {
                val text = try {
                    channel.socket.receive()
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    finish(e as? LinkException ?: LinkException.Closed(1006, ""))
                    return@launch
                }
                decodeJsonOrNull(text)?.let(::handle)
            }
        }
        scope.launch {
            while (isActive) {
                delay(pingMs)
                if (quiet) return@launch
                try {
                    enqueue(jsonOf("t" to "ping"))
                } catch (e: LinkException) {
                    finish(e)
                }
            }
        }
    }

    // ── Nur auf `confined` aufrufen ─────────────────────────────────────────

    private fun enqueue(value: JsonElement) {
        if (isClosed || quiet) throw LinkException.Closed(1000, "")
        channel.send(value)
    }

    private fun enqueueSealed(value: JsonElement) {
        val s = session?.takeIf { !quiet } ?: throw LinkException.BoxOffline()
        enqueue(jsonOf("t" to "data", "d" to s.seal(value)))
    }

    private fun handle(m: JsonElement) {
        when (m["t"].string) {
            "mbox" -> {
                mailbox?.complete(m)
                mailbox = null
            }
            "box_offline" -> {
                dropSession()
                welcome = null
                handshake = null
                failWaiting(LinkException.BoxOffline())
                sink.trySend(LinkEvent.BoxOffline)
                // Ein offener Befehl kann noch unterwegs sein: hart trennen und neu verbinden.
                if (unanswered.isNotEmpty()) finish(LinkException.BoxOffline())
            }
            "box_online" -> scope.launch {
                try {
                    startHandshake()
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    // Bleibt ohne Sitzung; beim nächsten `box_online` der nächste Versuch.
                }
            }
            "error" -> if (m["e"].string == "box_offline") failWaiting(LinkException.BoxOffline())
            "data" -> {
                val d = m["d"].string ?: return
                try {
                    onData(d)
                } catch (e: Exception) {
                    // Entschlüsselung oder Protokoll kaputt: Verbindung aufgeben, die App verbindet neu.
                    val error = e as? LinkException ?: LinkException.ProtocolError("data")
                    ready?.completeExceptionally(error)
                    finish(error)
                }
            }
        }
    }

    private fun onData(d: String) {
        handshake?.let { hs ->
            val result = hs.onHs2(decodeClear(d))
            handshake = null
            session = result.session
            enqueue(jsonOf("t" to "data", "d" to encodeClear(result.hs3)))
            return
        }
        val msg = (session ?: return).open(d)
        if (welcome == null) {
            if (msg["t"].string != "welcome") throw LinkException.ProtocolError("welcome_expected")
            welcome = msg
            ready?.complete(msg)
            ready = null
            sink.trySend(LinkEvent.Connected(msg))
            return
        }
        when (msg["t"].string) {
            "res" -> {
                val id = msg["id"].string.orEmpty()
                // Auch wenn der Aufrufer nicht mehr wartet: Der Befehl ist damit beantwortet.
                if (unanswered.remove(id) && unanswered.isEmpty()) channel.socket.discardOnClose(false)
                pending.remove(id)?.complete(LinkResponse(msg["s"].long?.toInt() ?: 0, msg["b"] ?: json(null)))
            }
            "live" -> sink.trySend(LinkEvent.Live(msg["status"] ?: json(null), msg["ts"].string))
            else -> sink.trySend(LinkEvent.Message(msg))
        }
    }

    private fun dropSession() {
        session?.destroy()
        session = null
    }

    private fun failWaiting(error: LinkException) {
        ready?.completeExceptionally(error)
        ready = null
        val waiting = pending.values.toList()
        pending.clear()
        waiting.forEach { it.completeExceptionally(error) }
    }

    private fun finish(error: LinkException?) {
        if (isClosed) return
        isClosed = true
        dropSession()
        val reason = error ?: LinkException.Closed(1000, "")
        failWaiting(reason)
        mailbox?.completeExceptionally(reason)
        mailbox = null
        sink.trySend(LinkEvent.Closed(error))
        sink.close()
        // Auch wenn die Gegenstelle geschlossen hat, die eigene Seite zumachen.
        if (unanswered.isNotEmpty()) channel.socket.abort() else channel.close()
        scope.cancel()
    }

    // ── Handshake ───────────────────────────────────────────────────────────

    /** Beim Verbinden und wenn die Box wieder da ist. */
    private suspend fun startHandshake(timeoutMs: Long = 15_000) = withContext(confined) {
        dropSession()
        welcome = null
        val hs = DeviceHandshake(boxPublicRaw, signer)
        handshake = hs
        // Erst warten, dann senden; sonst könnte die Begrüßung vor dem Warten ankommen.
        ready?.completeExceptionally(LinkException.Handshake("superseded"))
        val waiter = CompletableDeferred<JsonElement>()
        ready = waiter
        enqueue(jsonOf("t" to "data", "d" to encodeClear(hs.hello())))
        withLinkTimeout(timeoutMs) { waiter.await() }
    }

    // ── Öffentliche Aufrufe ─────────────────────────────────────────────────

    override suspend fun request(
        method: String,
        path: String,
        body: JsonElement?,
        timeoutMs: Long,
        gate: SendGate?,
    ): LinkResponse = withContext(confined) {
        if (!sessionReady || quiet) throw LinkException.BoxOffline()
        val id = (nextId++).toString()
        val waiter = CompletableDeferred<LinkResponse>()
        pending[id] = waiter
        try {
            val fields = arrayOf("t" to "req", "id" to id, "m" to method, "p" to path)
            val message = if (body == null) jsonOf(*fields) else jsonOf(*fields, "b" to body)
            // Vor dem Versiegeln: Ein verworfener Befehl darf keinen Zähler verbrauchen.
            if (gate != null) {
                if (!gate.pass()) throw LinkException.NotSent()
                unanswered += id
                channel.socket.discardOnClose(true)
            }
            enqueueSealed(message)
            withLinkTimeout(timeoutMs) { waiter.await() }
        } catch (e: LinkException.Timeout) {
            // Ein Befehl ohne Antwort: trennen, damit nichts Gepuffertes nachkommt. Lesende
            // Anfragen lassen die Verbindung bestehen.
            if (gate != null) finish(e)
            throw e
        } finally {
            pending.remove(id)
        }
    }

    override suspend fun onlyAwaitAnswers() = withContext(confined) { quiet = true }

    override suspend fun subscribe(live: Boolean, intervalMs: Int) = withContext(confined) {
        enqueueSealed(jsonOf("t" to "sub", "live" to live, "intervalMs" to intervalMs))
    }

    /** Briefkasten am Relay: letzter Stand und Ereignisse, entschlüsselt. */
    override suspend fun fetchMailbox(timeoutMs: Long): List<MailboxItem> = withContext(confined) {
        mailbox?.completeExceptionally(LinkException.ProtocolError("superseded"))
        val waiter = CompletableDeferred<JsonElement>()
        mailbox = waiter
        val answer = try {
            enqueue(jsonOf("t" to "mbox_get"))
            withLinkTimeout(timeoutMs) { waiter.await() }
        } finally {
            if (mailbox === waiter) mailbox = null
        }
        val key = Base64Url.decode(credentials.mailboxKey, 32)
        val items = answer["items"].array.orEmpty().mapNotNull { item ->
            val id = item["id"].string ?: return@mapNotNull null
            val d = item["d"].string ?: return@mapNotNull null
            try {
                MailboxItem(
                    id, item["slot"].string,
                    Instant.ofEpochMilli(item["ts"].long ?: 0),
                    openMailbox(key, credentials.devId, d),
                )
            } catch (_: LinkException) {
                null
            }
        }
        key.wipe()
        items
    }

    override suspend fun ackMailbox(ids: List<String>) = withContext(confined) {
        enqueue(jsonOf("t" to "mbox_ack", "ids" to ids))
    }

    /** Schließt auch dann, wenn der Aufrufer gerade abgebrochen wird. */
    override suspend fun close() = withContext(NonCancellable + confined) { finish(null) }

    companion object {
        /**
         * Verbinden über genau einen Weg. Wirft, wenn die Anmeldung scheitert. Ist die Box über
         * das Relay nicht da, steht die Verbindung trotzdem, aber noch ohne Sitzung.
         */
        suspend fun connect(
            credentials: LinkCredentials,
            signer: LinkSigner,
            route: LinkRoute,
            connectTimeoutMs: Long = 5_000,
            pingMs: Long = 25_000,
            socketFactory: SocketFactory = OkHttpLinkSocket.Factory,
        ): DeviceConnection {
            // Wird der Aufrufer abgebrochen, bevor er die fertige Verbindung bekommt, wirft
            // `withContext` beim Zurückwechseln. Dann hat sie keinen Besitzer und wird hier geschlossen.
            var finished: DeviceConnection? = null
            try {
                return withContext(Dispatchers.IO) {
                    open(credentials, signer, route, connectTimeoutMs, pingMs, socketFactory).also { finished = it }
                }
            } catch (e: Throwable) {
                finished?.close()
                throw e
            }
        }

        private suspend fun open(
            credentials: LinkCredentials,
            signer: LinkSigner,
            route: LinkRoute,
            connectTimeoutMs: Long,
            pingMs: Long,
            socketFactory: SocketFactory,
        ): DeviceConnection {
            val channel = RelayChannel(socketFactory.open(route.url, connectTimeoutMs))
            var connection: DeviceConnection? = null
            var done = false
            try {
                val challenge = channel.next("challenge", connectTimeoutMs)["n"].string
                    ?: throw LinkException.ProtocolError("challenge")
                val sig = signer.sign(relayAuthData("device", challenge))
                channel.send(
                    jsonOf(
                        "t" to "auth", "role" to "device", "ticket" to credentials.ticket,
                        "pub" to Base64Url.encode(signer.publicRaw), "sig" to Base64Url.encode(sig),
                    ),
                )
                val boxOnline = channel.next("ok", 10_000)["boxOnline"].bool == true
                // Im Heimnetz hängt die Box immer am eingebetteten Relay. Fehlt sie, antwortet
                // dort etwas anderes: Fehlschlag, nächster Weg.
                if (route.kind == LinkRoute.Kind.LAN && !boxOnline) throw LinkException.BoxOffline()
                val c = DeviceConnection(channel, route, credentials, signer)
                connection = c
                c.startLoops(pingMs)
                if (boxOnline) c.startHandshake()
                done = true
                return c
            } finally {
                // Gilt auch beim Abbruch: Keine halbfertige Verbindung bleibt offen.
                if (!done) connection?.close() ?: channel.close()
            }
        }
    }
}
