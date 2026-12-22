// ConnectionTest.kt: Verhalten der Verbindung mit einer Gegenstelle nach Skript.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.net.InetAddress

class ConnectionTest {
    private val box = SoftwareSigner.generate()
    private val dev = SoftwareSigner.generate()

    private fun run(block: suspend kotlinx.coroutines.CoroutineScope.() -> Unit) =
        runBlocking { withTimeout(20_000, block) }

    private suspend fun connect(
        socket: LinkSocket,
        route: LinkRoute = Fixtures.relayRoute,
        perms: List<String> = listOf("read"),
        pingMs: Long = 25_000,
    ) = DeviceConnection.connect(
        Fixtures.credentials(box, dev, perms = perms), dev, route, 1_000,
        socketFactory = { _, _ -> socket }, pingMs = pingMs,
    )

    private fun online(fake: FakeBox): FakeSocket {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(true))
        socket.onSend = fake::answer
        return socket
    }

    @Test
    fun remoteCloseClosesOwnSocketAndEndsEvents() = run {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(false))
        val conn = connect(socket)
        socket.remoteClose(4003, "device_not_allowed")
        val last = conn.events.toList().last() as LinkEvent.Closed
        assertTrue(last.error!!.isFinalForDevice)
        assertTrue("eigene Seite nicht geschlossen", socket.closeCount >= 1)
        assertFails<LinkException> { conn.request("GET", "/api/status") }
    }

    @Test
    fun lanWithoutBoxIsFailure() = run {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(false))
        val lan = LinkRoute("ws://192.168.1.60:8080/api/mobile-link/ws", LinkRoute.Kind.LAN)
        assertFails<LinkException.BoxOffline> { connect(socket, lan) }
        assertTrue(socket.closeCount >= 1)
    }

    @Test
    fun boxOfflineDuringHandshakeFailsFast() = run {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(true))
        socket.onSend = { if (it["t"].string == "data") listOf(jsonOf("t" to "box_offline")) else emptyList() }
        val started = System.nanoTime()
        assertFails<LinkException.BoxOffline> { connect(socket) }
        assertTrue("wartet bis zur Frist", System.nanoTime() - started < 3_000_000_000)
        assertTrue(socket.closeCount >= 1)
    }

    @Test
    fun silentPeerTimesOutAndIsClosed() = run {
        val socket = FakeSocket()
        assertFails<LinkException.Timeout> { connect(socket) }
        assertTrue(socket.closeCount >= 1)
    }

    @Test
    fun foreignBoxSignatureIsRejected() = run {
        val socket = online(FakeBox(box, dev, signAs = SoftwareSigner.generate()))
        assertFails<LinkException.BoxSignatureInvalid> { connect(socket) }
        assertTrue(socket.closeCount >= 1)
    }

    @Test
    fun cancellationWhileConnectingLeavesNothingOpen() = run {
        val socket = FakeSocket(Fixtures.challenge)
        val job = launch { DeviceConnection.connect(Fixtures.credentials(box, dev), dev, Fixtures.relayRoute, 10_000) { _, _ -> socket } }
        while (socket.sent.isEmpty()) delay(5)
        job.cancel(CancellationException("Hintergrund"))
        job.join()
        assertTrue("Socket blieb offen", socket.closeCount >= 1)
    }

    @Test
    fun parallelRequestsKeepCounterOrder() = run {
        val fake = FakeBox(box, dev)
        val conn = connect(online(fake))
        val answers = (1..50).map { i -> async(kotlinx.coroutines.Dispatchers.Default) { conn.request("GET", "/api/status?$i") } }.awaitAll()
        assertTrue(answers.all { it.status == 200 })
        assertEquals(50, fake.requests.size)
        conn.close()
    }

    @Test
    fun timedOutControlRequestIsSentExactlyOnce() = run {
        val fake = FakeBox(box, dev)
        fake.onRequest = { null }
        val socket = online(fake)
        val conn = connect(socket)
        assertFails<LinkException.Timeout> { conn.request("POST", "/api/control/stop", jsonOf(), 200) }
        // Auch nach „Box weg, Box wieder da“ mit neuem Handshake geht nichts erneut hinaus.
        socket.push(jsonOf("t" to "box_offline"))
        socket.push(jsonOf("t" to "box_online"))
        while (fake.sessions.size < 2) delay(5)
        while (!conn.isSessionReady()) delay(5)
        assertEquals(1, fake.requests.size)
        conn.close()
    }

    @Test
    fun interruptedRequestFailsAndIsNotRepeated() = run {
        val fake = FakeBox(box, dev)
        fake.onRequest = { null }
        val socket = online(fake)
        val conn = connect(socket)
        val pending = async { runCatching { conn.request("POST", "/api/control/stop", jsonOf()) } }
        while (fake.requests.isEmpty()) delay(5)
        socket.push(jsonOf("t" to "box_offline"))
        assertTrue(pending.await().exceptionOrNull() is LinkException.BoxOffline)
        assertFails<LinkException.BoxOffline> { conn.request("GET", "/api/status") }
        assertEquals(1, fake.requests.size)
        conn.close()
    }

    @Test
    fun closedGateSendsNothingAndLeavesTheSessionIntact() = run {
        val fake = FakeBox(box, dev)
        val conn = connect(online(fake))
        val gate = SendGate()
        assertTrue(gate.close())
        assertFails<LinkException.NotSent> { conn.request("POST", "/api/control/resume", jsonOf(), gate = gate) }
        assertTrue(fake.requests.isEmpty())
        // Der verworfene Befehl hat keinen Zähler verbraucht: Die Sitzung läuft weiter.
        assertEquals(200, conn.request("GET", "/api/status").status)
        assertFalse("verworfen bleibt verworfen", gate.pass())
        conn.close()
    }

    /** Genau einer gewinnt, auch wenn im selben Moment verworfen und übergeben wird. */
    @Test
    fun gateIsDecidedExactlyOnceUnderContention() {
        repeat(2_000) {
            var passed = false
            val gate = SendGate { passed = true }
            val start = java.util.concurrent.CountDownLatch(1)
            val sender = java.util.concurrent.CompletableFuture.supplyAsync { start.await(); gate.pass() }
            val dropper = java.util.concurrent.CompletableFuture.supplyAsync { start.await(); gate.close() }
            start.countDown()
            assertTrue(sender.get() != dropper.get())
            assertEquals(sender.get(), passed)
        }
    }

    @Test
    fun unansweredCommandAbortsButUnansweredReadDoesNot() = run {
        val seen = listOf("GET" to null, "POST" to SendGate()).map { (method, gate) ->
            val fake = FakeBox(box, dev)
            fake.onRequest = { null }
            val socket = online(fake)
            val conn = connect(socket)
            assertFails<LinkException.Timeout> { conn.request(method, "/api/status", null, 200, gate) }
            val usable = conn.isSessionReady()
            val atTimeout = socket.aborted
            conn.close()
            // Erst das Schließen zeigt, ob eine Abfrage ohne Antwort normal getrennt wird.
            "$method: nutzbar=$usable, hart bei Frist=$atTimeout, hart beim Schließen=${socket.aborted}"
        }
        val expected = listOf(
            "GET: nutzbar=true, hart bei Frist=false, hart beim Schließen=false",
            "POST: nutzbar=false, hart bei Frist=true, hart beim Schließen=true",
        )
        assertEquals(expected, seen)
    }

    /** Eine offene Abfrage ist kein Grund zum Trennen, wenn das Relay die Anlage abmeldet. */
    @Test
    fun offlineBoxDuringAReadKeepsTheConnection() = run {
        val fake = FakeBox(box, dev).also { it.onRequest = { null } }
        val socket = online(fake)
        val conn = connect(socket)
        val pending = async { runCatching { conn.request("GET", "/api/status") } }
        while (fake.requests.isEmpty()) delay(5)
        socket.push(jsonOf("t" to "box_offline"))
        assertTrue(pending.await().exceptionOrNull() is LinkException.BoxOffline)
        delay(100)
        assertEquals("Verbindung bleibt offen", 0, socket.closeCount)
        conn.close()
        assertFalse("normal getrennt", socket.aborted)
    }

    /** Hart getrennt wird nur, solange ein übergebener Befehl unbeantwortet ist. */
    @Test
    fun onlyAnUnansweredCommandMakesTheConnectionDiscardItsBuffer() = run {
        val fake = FakeBox(box, dev)
        val socket = online(fake)
        val conn = connect(socket)
        conn.request("GET", "/api/status")
        assertTrue("Lesen ändert nichts", socket.discards.isEmpty())
        conn.request("POST", "/api/control/stop", jsonOf(), gate = SendGate())
        assertEquals("nach der Antwort wieder normal", listOf(true, false), socket.discards)
        conn.close()
        assertFalse("nach der Antwort normal getrennt", socket.aborted)

        // Endet die Verbindung von selbst, während ein Befehl offen ist, gilt dasselbe wie bei der Frist.
        val silent = FakeBox(box, dev).also { it.onRequest = { null } }
        val broken = online(silent)
        val second = connect(broken)
        val pending = async { runCatching { second.request("POST", "/api/control/resume", jsonOf(), gate = SendGate()) } }
        while (silent.requests.isEmpty()) delay(5)
        assertEquals(listOf(true), broken.discards)
        broken.remoteClose(1006, "")
        assertTrue(pending.await().isFailure)
        second.events.toList()
        assertTrue("offener Befehl: hart getrennt", broken.aborted)
    }

    /** Beim Verlassen: Der offene Befehl bekommt noch seine Antwort, sonst geht nichts mehr hinaus. */
    @Test
    fun whileOnlyAwaitingAnswersNothingElseIsSent() = run {
        val fake = FakeBox(box, dev).also { it.onRequest = { null } }
        val socket = online(fake)
        val conn = connect(socket, pingMs = 50)
        val pending = async { runCatching { conn.request("POST", "/api/control/stop", jsonOf(), gate = SendGate()) } }
        while (fake.requests.isEmpty() || socket.sent.none { it["t"].string == "ping" }) delay(5)
        conn.onlyAwaitAnswers()
        val before = socket.sent.size
        val gate = SendGate()
        assertFails<LinkException> { conn.request("GET", "/api/status", null, 300) }
        assertFails<LinkException> { conn.request("POST", "/api/control/resume", jsonOf(), 300, gate) }
        assertFalse("nie übergeben", gate.passed)
        assertFails<LinkException> { conn.subscribe(true) }
        assertFails<LinkException> { conn.ackMailbox(listOf("1")) }
        delay(300)
        assertEquals("auch kein Ping", before, socket.sent.size)
        assertEquals("wartet noch, die Verbindung steht", 0, socket.closeCount)
        val id = fake.requests.single()["id"]
        socket.push(fake.data(jsonOf("t" to "res", "id" to id, "s" to 200, "b" to jsonOf("ok" to true))))
        assertEquals("Antwort kommt noch an", 200, pending.await().getOrNull()?.status)
        conn.close()
        assertFalse("beantwortet: normal getrennt", socket.aborted)
    }

    /**
     * Ohne Pings bemerkt die Verbindung ein totes Netz nicht selbst. Das Ende der Frist trennt
     * trotzdem sofort und hart, und der wartende Befehl endet damit.
     */
    @Test
    fun closingWhileOnlyAwaitingAnswersNeedsNoPingsAndIsHard() = run {
        val fake = FakeBox(box, dev).also { it.onRequest = { null } }
        val socket = online(fake)
        val conn = connect(socket, pingMs = 50)
        val pending = async { runCatching { conn.request("POST", "/api/control/stop", jsonOf(), gate = SendGate()) } }
        while (fake.requests.isEmpty() || socket.sent.none { it["t"].string == "ping" }) delay(5)
        conn.onlyAwaitAnswers()
        val before = socket.sent.size
        delay(500)
        assertEquals("still", before, socket.sent.size)
        assertTrue("wartet noch", pending.isActive)
        withTimeout(1_000) {
            conn.close()
            assertTrue(pending.await().isFailure)
        }
        assertTrue(socket.aborted)
        assertEquals(before, socket.sent.size)
    }

    /** Meldet das Relay die Box ab, kann der Befehl dort noch liegen: trennen statt weiterbenutzen. */
    @Test
    fun commandLostToAnOfflineBoxEndsTheConnection() = run {
        val fake = FakeBox(box, dev).also { it.onRequest = { null } }
        val socket = online(fake)
        val conn = connect(socket)
        val pending = async { runCatching { conn.request("POST", "/api/control/stop", jsonOf(), gate = SendGate()) } }
        while (fake.requests.isEmpty()) delay(5)
        socket.push(jsonOf("t" to "box_offline"))
        assertTrue(pending.await().exceptionOrNull() is LinkException.BoxOffline)
        val ended = withTimeoutOrNull(2_000) { conn.events.toList() } != null
        assertTrue("Zeitgrenze: Verbindung nach „Anlage offline“ nicht beendet", ended)
        assertTrue("hart getrennt", socket.aborted)
    }

    /** Bricht nur der Aufrufer ab, zählt die spätere Antwort trotzdem: Danach wird normal getrennt. */
    @Test
    fun answerAfterTheCallerGaveUpStillEndsTheDiscarding() = run {
        val fake = FakeBox(box, dev).also { it.onRequest = { null } }
        val socket = online(fake)
        val conn = connect(socket)
        val caller = launch { conn.request("POST", "/api/control/stop", jsonOf(), gate = SendGate()) }
        while (fake.requests.isEmpty()) delay(5)
        caller.cancelAndJoin()
        val id = fake.requests.single()["id"]
        socket.push(fake.data(jsonOf("t" to "res", "id" to id, "s" to 200, "b" to jsonOf("ok" to true))))
        withTimeoutOrNull(2_000) { while (socket.discards.size < 2) delay(5) }
        assertEquals("Zeitgrenze: Antwort beendet das harte Trennen", listOf(true, false), socket.discards)
        conn.close()
        assertFalse(socket.aborted)
    }

    @Test
    fun replayedFrameEndsTheSession() = run {
        val fake = FakeBox(box, dev)
        val socket = online(fake)
        val conn = connect(socket)
        val frame = fake.data(jsonOf("t" to "live", "status" to jsonOf("soc" to 50)))
        socket.push(frame)
        socket.push(frame)
        val events = conn.events.toList()
        assertEquals(1, events.count { it is LinkEvent.Live })
        assertTrue((events.last() as LinkEvent.Closed).error is LinkException.DecryptFailed)
        assertTrue(socket.closeCount >= 1)
    }

    @Test
    fun firstEncryptedMessageMustBeTheWelcome() = run {
        val fake = FakeBox(box, dev)
        fake.welcome = jsonOf("t" to "live", "status" to jsonOf())
        assertFails<LinkException.ProtocolError> { connect(online(fake)) }
    }

    @Test
    fun mailboxSkipsForeignEntries() = run {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(false))
        val good = jsonOf("t" to "latest", "ts" to "2026-10-22T10:00:00.000Z", "status" to jsonOf("soc" to 50))
        socket.onSend = {
            if (it["t"].string != "mbox_get") emptyList() else listOf(
                jsonOf(
                    "t" to "mbox",
                    "items" to listOf(
                        jsonOf("id" to "a", "slot" to "latest", "ts" to 5, "d" to Fixtures.sealMailbox(dev.id, good)),
                        jsonOf("id" to "b", "ts" to 5, "d" to Fixtures.sealMailbox("anderes", good)),
                        jsonOf("id" to "c", "ts" to 5, "d" to "kaputt!"),
                    ),
                ),
            )
        }
        val conn = connect(socket)
        assertEquals(listOf("a"), conn.fetchMailbox().map { it.id })
        conn.close()
    }

    @Test
    fun quickLinkStopsWhenUnpairedButTriesRelayAfterForeignLanBox() = run {
        val tried = ArrayList<String>()
        fun quick(reason: String) = QuickLink(
            Fixtures.credentials(box, dev, lan = listOf("ws://192.168.1.2/api/mobile-link/ws")), dev,
            socketFactory = { url, _ -> FakeSocket().also { tried += url; it.remoteClose(4003, reason) } },
        )
        assertFails<LinkException.Closed> { quick("device_not_allowed").connect() }
        assertEquals(1, tried.size)
        tried.clear()
        assertFails<LinkException.Closed> { quick("box_not_allowed").connect() }
        assertEquals(2, tried.size)
    }

    @Test
    fun quickRequestNeverSwitchesWithoutSession() = run {
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(false))
        val quick = QuickLink(Fixtures.credentials(box, dev), dev, socketFactory = { _, _ -> socket })
        assertFails<LinkException.BoxOffline> { quick.request("POST", "/api/control/stop", jsonOf()) }
        assertFalse(socket.sent.any { it["t"].string == "data" })
    }

    @Test
    fun pairingTriesNextRouteAfterForeignBox() = run {
        val secret = bytes(32, 9)
        val payload = PairPayload.parse(
            "dvhub://pair?v=1&b=${Base64Url.encode(box.publicRaw)}&s=${Base64Url.encode(secret)}" +
                "&e=4102444800&n=Test&l=evil.invalid%3A1&r=ws%3A%2F%2Fgood.invalid%2Fv1%2Fws",
        )
        val evil = pairingPeer(SoftwareSigner.generate(), secret)
        val good = pairingPeer(box, secret)
        var code = ""
        val creds = pairDevice(
            payload, dev, "Gerät", "Test", connectTimeoutMs = 2_000,
            socketFactory = { url, _ -> if ("evil" in url) evil else good },
        ) { code = it }
        assertEquals(box.id, creds.boxId)
        assertEquals(6, code.length)
        assertTrue(evil.closeCount >= 1)
        assertTrue(good.closeCount >= 1)
        assertFalse("Schlüssel in toString", creds.toString().contains(creds.mailboxKey))
        assertEquals(creds, LinkCredentials.fromJson(decodeJson(creds.toJson().encoded())))
    }

    private fun pairingPeer(signer: LinkSigner, secret: ByteArray): FakeSocket {
        val socket = FakeSocket(Fixtures.challenge)
        var session: LinkSession? = null
        socket.onSend = fun(msg): List<kotlinx.serialization.json.JsonElement> {
            if (msg["t"].string == "auth") return listOf(Fixtures.ok(true))
            val d = msg["d"].string ?: return emptyList()
            session?.let { s ->
                s.open(d)
                val ok = jsonOf(
                    "t" to "p_ok", "dev" to dev.id, "name" to "Gerät", "perms" to listOf("read"),
                    "box" to jsonOf("id" to signer.id, "name" to "Test"), "ticket" to jsonOf("v" to 1),
                    "mailboxKey" to Base64Url.encode(bytes(32, 1)),
                )
                return listOf(jsonOf("t" to "p_wait"), ok).map { jsonOf("t" to "data", "d" to s.seal(it)) }
            }
            val p1 = decodeClear(d)
            val eD = Base64Url.decode(p1["e"].string!!, 32)
            val eph = Ephemeral()
            val nonce = randomBytes(16)
            val th = transcript(
                Labels.PAIR, PROTOCOL_VERSION, signer.publicRaw, eD,
                Base64Url.decode(p1["n"].string!!, 16), eph.publicRaw, nonce,
            )
            val keys = SessionKeys(eph.shared(eD), hmacSha256(secret, th), Labels.PAIR_KEYS)
            session = LinkSession(keys.boxToDevice, keys.deviceToBox, th)
            val p2 = jsonOf(
                "t" to "p2", "e" to Base64Url.encode(eph.publicRaw), "n" to Base64Url.encode(nonce),
                "sig" to Base64Url.encode(signer.sign(th)),
            )
            return listOf(jsonOf("t" to "data", "d" to encodeClear(p2)))
        }
        return socket
    }

    // ── Kein Klartext außerhalb des Heimnetzes ──────────────────────────────

    @Test
    fun onlyHomeNetworkCountsAsLocal() {
        val local = listOf("127.0.0.1", "10.1.2.3", "172.16.0.1", "172.31.255.1", "192.168.1.5", "169.254.1.1", "100.64.0.1", "100.127.0.1", "::1", "fe80::1", "fd12::1")
        val public = listOf("8.8.8.8", "172.32.0.1", "100.63.0.1", "100.128.0.1", "192.169.0.1", "2a01:4f8::1", "0.0.0.0")
        for (a in local) assertTrue(a, LocalNetwork.isLocal(InetAddress.getByName(a)))
        for (a in public) assertFalse(a, LocalNetwork.isLocal(InetAddress.getByName(a)))
    }

    @Test
    fun socketRefusesPublicAddressesWhateverTheNameWas() {
        // Wie nach einer DNS-Antwort: Name des Heimnetzes, aber öffentliche Adresse.
        val public = InetAddress.getByAddress("dvhub.local", byteArrayOf(8, 8, 8, 8))
        for (connect in listOf<(java.net.Socket) -> Unit>(
            { it.connect(java.net.InetSocketAddress(public, 80), 500) },
            { it.connect(java.net.InetSocketAddress(public, 80)) },
            { it.connect(java.net.InetSocketAddress.createUnresolved("dvhub.local", 80), 500) },
        )) LocalNetwork.LocalSockets().createSocket().use { socket -> assertFails<LocalNetwork.Blocked> { connect(socket) } }
        assertFails<LocalNetwork.Blocked> { LocalNetwork.LocalSockets().createSocket("127.0.0.1", 80) }
        // Gemischte DNS-Antwort: Es bleibt nur die Adresse im Heimnetz.
        val dns = LocalNetwork.LocalFirstDns { listOf("8.8.8.8", "192.168.1.5").map(InetAddress::getByName) }
        assertEquals(listOf("192.168.1.5"), dns.lookup("x").map { it.hostAddress })
    }

    /**
     * Auch Schreibweisen, die OkHttp selbst als IP-Adresse deutet und ohne DNS anwählt:
     * 134744072, 8.8.2056 und 8.526344 sind andere Schreibweisen von 8.8.8.8.
     */
    @Test
    fun cleartextToPublicAddressIsRefusedInEveryNotation() = run {
        val hosts = listOf(
            "8.8.8.8", "[2a01:4f8::1]", "134744072", "8.8.2056", "8.526344", "[::ffff:8.8.8.8]",
            // hex, oktal, Punkt am Ende, Unicode-Ziffern, NAT64, %-kodiert
            "0x08080808", "0x8.0x8.0x8.0x8", "010.010.010.010", "8.8.8.8.", "８.８.８.８", "[64:ff9b::808:808]",
            "%38.8.8.8",
            // Benutzerteil oder Rückstrich soll ein privates Ziel vortäuschen
            "192.168.1.5@8.8.8.8", "8.8.8.8\\@192.168.1.5",
        )
        for (host in hosts) {
            val error = runCatching {
                val socket = OkHttpLinkSocket.Factory.open("ws://$host/v1/ws", 1_000)
                try {
                    withTimeout(5_000) { socket.receive() }
                } finally {
                    socket.close()
                }
            }.exceptionOrNull()
            assertTrue("$host: ${error?.javaClass?.simpleName}", error is LinkException.CleartextBlocked)
        }
        assertFails<LinkException.CleartextBlocked> { OkHttpLinkSocket.Factory.open("ws://a:b:c/x", 100) }
        assertFails<LinkException.NoRoute> { OkHttpLinkSocket.Factory.open("wss://a:b:c/x", 100) }
    }

    /**
     * Nur eindeutig geschriebene Adressen gelten als privat. Diese hier zeigen zwar auf localhost,
     * aber Netzwerkbibliotheken lesen solche Schreibweisen nicht alle gleich.
     */
    @Test
    fun ambiguousSpellingsOfPrivateAddressesAreRefusedToo() = run {
        java.net.ServerSocket(0, 5, InetAddress.getByName("127.0.0.1")).use { server ->
            for (host in listOf("127.1", "2130706433", "0x7f000001", "0177.0.0.1", "127.0.0.1.", "１２７.0.0.1", "u@127.0.0.1")) {
                val error = runCatching {
                    OkHttpLinkSocket.Factory.open("ws://$host:${server.localPort}/v1/ws", 500)
                }.exceptionOrNull()
                assertTrue("$host: ${error?.javaClass?.simpleName}", error is LinkException.CleartextBlocked)
            }
            // Keine Verbindung kam an; die eindeutige Schreibweise kommt durch.
            server.soTimeout = 300
            assertFails<java.net.SocketTimeoutException> { server.accept() }
            val socket = OkHttpLinkSocket.Factory.open("ws://127.0.0.1:${server.localPort}/v1/ws", 500)
            server.soTimeout = 5_000
            server.accept().close()
            socket.close()
        }
    }

    @Test
    fun ordinaryHomeNetworkUrlsStayAllowed() {
        for (ok in listOf(
            "ws://192.168.1.5:8080/api/mobile-link/ws", "ws://10.0.0.1/x", "ws://dvhub.local/x", "ws://dvhub/x",
            "ws://dvhub.fritz.box:8080/x", "ws://[fd12::1]:8080/x", "ws://[fe80::1]/x", "ws://box-2.lan/x", "ws://100.64.0.1/x",
        )) assertTrue(ok, SocketUrl.isUnambiguous(ok))
    }

    /**
     * Abbruch genau zwischen „Verbindung steht“ und der Rückkehr zum Aufrufer: Er bekommt die
     * Verbindung nie, also muss `connect` sie selbst schließen.
     */
    @Test
    fun cancellationDuringHandoverClosesTheFinishedConnection() = run {
        val queue = java.util.concurrent.LinkedBlockingQueue<Runnable>()
        val manual = object : kotlinx.coroutines.CoroutineDispatcher() {
            override fun dispatch(context: kotlin.coroutines.CoroutineContext, block: Runnable) = queue.put(block)
        }
        val socket = FakeSocket(Fixtures.challenge, Fixtures.ok(false))
        val job = kotlinx.coroutines.CoroutineScope(manual).launch { connect(socket) }
        fun next() = queue.poll(5, java.util.concurrent.TimeUnit.SECONDS) ?: error("nichts eingereiht")
        next().run()
        // Die fertige Verbindung liegt jetzt zur Übergabe bereit, der Aufrufer wird vorher abgebrochen.
        val handover = next()
        assertEquals(0, socket.closeCount)
        job.cancel()
        handover.run()
        while (!job.isCompleted) next().run()
        assertTrue("Verbindung ohne Besitzer blieb offen", socket.closeCount >= 1)
    }

    @Test
    fun quickLinkHandsOutRenewedCredentials() = run {
        val fake = FakeBox(box, dev)
        fake.welcome = jsonOf(
            "t" to "welcome", "perms" to listOf("read"), "ticket" to jsonOf("v" to 2),
            "relay" to "wss://neu.invalid/v1/ws",
        )
        val renewed = ArrayList<LinkCredentials>()
        val quick = QuickLink(
            Fixtures.credentials(box, dev), dev, socketFactory = { _, _ -> online(fake) },
            onCredentials = { renewed += it },
        )
        quick.request("GET", "/api/status")
        assertEquals(2L, renewed.single().ticket["v"].long)
        assertEquals("wss://neu.invalid/v1/ws", renewed.single().relay)
    }

    @Test
    fun eventsDeliverConnectedWithTheFreshTicket() = run {
        val conn = connect(online(FakeBox(box, dev)))
        val event = conn.events.first() as LinkEvent.Connected
        assertEquals(2L, event.welcome["ticket"]["v"].long)
        conn.close()
        conn.close()
    }
}
