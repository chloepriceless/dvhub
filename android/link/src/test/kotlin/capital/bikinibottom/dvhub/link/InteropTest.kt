// InteropTest.kt: gegen die echte Node-Gegenstelle (ios/interop/harness.mjs startet das
// echte Relay und den echten Box-Agenten auf localhost). Ohne DVHUB_INTEROP_QR_FILE übersprungen.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.net.URI
import java.time.Duration
import java.time.Instant

class InteropTest {
    private val qrFile = System.getenv("DVHUB_INTEROP_QR_FILE")?.let(::File)
    private val harnessPid = System.getenv("DVHUB_INTEROP_HARNESS_PID")

    @Before
    fun needsHarness() = assumeTrue("DVHUB_INTEROP_QR_FILE nicht gesetzt", qrFile != null)

    private fun run(block: suspend CoroutineScope.() -> Unit) = runBlocking { withTimeout(60_000, block) }

    private class Paired(val creds: LinkCredentials, val signer: SoftwareSigner, val payload: PairPayload)

    /** Wartet, bis die Gegenstelle nach der letzten Kopplung einen neuen QR-Code ausgibt. */
    private suspend fun freshPayload(): PairPayload {
        while (true) {
            val text = qrFile!!.takeIf { it.exists() }?.readText()?.trim().orEmpty()
            if (text.isNotEmpty() && text != lastQr) {
                lastQr = text
                val payload = PairPayload.parse(text)
                // Sicherung: Diese Tests sprechen nur mit diesem Rechner.
                for (url in payload.lan + listOfNotNull(payload.relay)) {
                    check(URI(url).host == "127.0.0.1") { "Interop nur gegen localhost" }
                }
                return payload
            }
            delay(100)
        }
    }

    private suspend fun pair(kind: LinkRoute.Kind): Paired {
        val payload = freshPayload()
        val signer = SoftwareSigner.generate()
        val url = if (kind == LinkRoute.Kind.LAN) payload.lan.first() else payload.relay!!
        var code = ""
        val creds = pairDevice(payload, signer, "Kotlin-Test", "JVM", url) { code = it }
        assertTrue("Vergleichscode fehlt", Regex("\\d{6}").matches(code))
        assertEquals("Vergleichscode der Box", File("${qrFile!!.path}.code").readText().trim(), code)
        assertEquals(signer.id, creds.devId)
        assertNotNull(verifyTicket(creds.ticket))
        return Paired(creds, signer, payload)
    }

    private suspend fun Paired.connect(kind: LinkRoute.Kind) =
        DeviceConnection.connect(creds, signer, creds.routes.first { it.kind == kind })

    @Test
    fun relayLiveValuesPermissionsAndMailbox() = run {
        val p = pair(LinkRoute.Kind.RELAY)
        val conn = p.connect(LinkRoute.Kind.RELAY)
        assertTrue(conn.isSessionReady())
        conn.subscribe(true, 1000)
        val live = conn.events.filterIsInstance<LinkEvent.Live>().take(2).toList()
        assertNotNull(live.first().status["soc"].double)
        val status = conn.request("GET", "/api/status")
        assertEquals(200, status.status)
        assertNotNull(status.body["victron"]["soc"].double)
        assertEquals(403, conn.request("GET", "/api/config").status)
        val stop = conn.request("POST", "/api/control/stop", jsonOf())
        if (p.creds.canControl) {
            assertEquals(200, stop.status)
            assertEquals(200, conn.request("POST", "/api/control/resume", jsonOf()).status)
        } else {
            assertEquals("control_not_allowed", stop.body["error"].string)
        }
        assertEquals(405, conn.request("DELETE", "/api/ev").status)
        delay(3_500)
        val latest = conn.fetchMailbox().first { it.slot == "latest" }
        assertNotNull(latest.message["status"]["soc"].double)
        conn.close()
    }

    @Test
    fun lanConnectsAndReconnectsWithNewKeys() = run {
        val p = pair(LinkRoute.Kind.LAN)
        repeat(2) {
            val conn = p.connect(LinkRoute.Kind.LAN)
            val series = conn.request("GET", "/api/telemetry/series?keys=pv_total_w,battery_soc_pct&maxResolution=900")
            assertEquals(200, series.status)
            conn.close()
        }
    }

    @Test
    fun qrCodeWorksOnlyOnce() = run {
        val p = pair(LinkRoute.Kind.RELAY)
        assertFails<LinkException> {
            pairDevice(p.payload, SoftwareSigner.generate(), "Zweitgerät", "JVM", p.payload.relay, waitTimeoutMs = 5_000)
        }
    }

    @Test
    fun forgedTicketAndWrongDeviceKeyAreRejected() = run {
        val p = pair(LinkRoute.Kind.RELAY)
        val route = p.creds.routes.first { it.kind == LinkRoute.Kind.RELAY }
        // Echtes Ticket, aber ein anderer Geräteschlüssel
        val thief = SoftwareSigner.generate()
        val stolen = assertFails<LinkException.Closed> { DeviceConnection.connect(p.creds, thief, route) }
        assertEquals(4002, stolen.code)
        // Selbst ausgestelltes Ticket ohne Signatur der Box
        val forged = jsonOf(
            "v" to 1, "box" to p.creds.boxPub, "dev" to thief.id, "exp" to 4_102_444_800,
            "sig" to Base64Url.encode(thief.sign("x".toByteArray())),
        )
        val creds = p.creds.copy(devId = thief.id, ticket = forged)
        assertEquals(4002, assertFails<LinkException.Closed> { DeviceConnection.connect(creds, thief, route) }.code)
        // Ticket mit verlängerter Laufzeit (Zeitversatz-Trick)
        val extended = json(p.creds.ticket.obj!! + ("exp" to json(p.creds.ticket["exp"].long!! + 1)))
        val longer = p.creds.copy(ticket = extended)
        assertEquals(4002, assertFails<LinkException.Closed> { DeviceConnection.connect(longer, p.signer, route) }.code)
    }

    @Test
    fun parallelRequestsKeepTheSessionAlive() = run {
        val conn = pair(LinkRoute.Kind.RELAY).connect(LinkRoute.Kind.RELAY)
        conn.subscribe(true, 1000)
        val codes = (1..24).map { async(Dispatchers.Default) { conn.request("GET", "/api/status").status } }.awaitAll()
        // 429 = Parallelgrenze der Box (gewollt)
        assertTrue("$codes", codes.all { it == 200 || it == 429 } && 200 in codes)
        assertEquals(2, conn.events.filterIsInstance<LinkEvent.Live>().take(2).toList().size)
        conn.close()
    }

    @Test
    fun quickLinkSnapshotAndEmergencyStop() = run {
        val p = pair(LinkRoute.Kind.RELAY)
        val conn = p.connect(LinkRoute.Kind.RELAY)
        val quick = QuickLink(p.creds, p.signer)
        val snap = quick.snapshot()
        assertTrue(snap.live)
        assertTrue(Duration.between(snap.at, Instant.now()).abs().seconds < 60)
        assertEquals("zweite Verbindung stört die erste", 200, conn.request("GET", "/api/status").status)
        conn.close()
        assumeTrue("HARNESS_PERMS=read,control fehlt", p.creds.canControl)
        val stop = quick.request("POST", "/api/control/stop", jsonOf())
        assertTrue(ControlOutcome.from(stop.response).applied)
        assertEquals(true, stop.after?.status?.emergencyStop)
        val resume = quick.request("POST", "/api/control/resume", jsonOf())
        assertEquals(ControlOutcome.Done, ControlOutcome.from(resume.response))
        assertEquals(false, resume.after?.status?.emergencyStop)
        val forbidden = quick.request("POST", "/api/config", jsonOf())
        assertEquals(ControlOutcome.NotAllowed, ControlOutcome.from(forbidden.response))
    }

    /** SIGUSR1 nimmt die Box vom Netz, SIGUSR2 bringt sie zurück (Prozess der Gegenstelle). */
    private fun signal(name: String) {
        check(ProcessBuilder("/bin/kill", "-$name", harnessPid!!).start().waitFor() == 0)
    }

    @Test
    fun boxGoesOfflineMailboxStaysAndSessionRecovers() = run {
        assumeTrue("DVHUB_INTEROP_HARNESS_PID nicht gesetzt", harnessPid != null)
        val p = pair(LinkRoute.Kind.RELAY)
        val conn = p.connect(LinkRoute.Kind.RELAY)
        conn.events.first { it is LinkEvent.Connected }
        delay(3_500)
        signal("USR1")
        try {
            conn.events.first { it is LinkEvent.BoxOffline }
            assertFalse(conn.isSessionReady())
            assertNotNull(conn.fetchMailbox().first { it.slot == "latest" }.message["status"]["soc"])
            assertFails<LinkException.BoxOffline> { conn.request("GET", "/api/status") }
            val quick = QuickLink(p.creds.copy(lan = emptyList()), p.signer)
            assertFalse(quick.snapshot().live)
            assertFails<LinkException.BoxOffline> { quick.request("POST", "/api/control/stop", jsonOf()) }
        } finally {
            signal("USR2")
        }
        conn.events.first { it is LinkEvent.Connected }
        assertEquals(200, conn.request("GET", "/api/status").status)
        conn.close()
    }

    private companion object {
        var lastQr = ""
    }
}
