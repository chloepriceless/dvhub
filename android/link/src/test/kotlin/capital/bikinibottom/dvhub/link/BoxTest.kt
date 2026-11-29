// BoxTest.kt: Ende zu Ende gegen einen echten DVhub-Server und ein echtes Relay auf localhost.
// Anders als InteropTest läuft hier der ganze Server, mit echten Routen und echter Freigabe.
// Ohne DVHUB_BOX_QR_FILE übersprungen. Siehe README, „Tests“.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Before
import org.junit.Test
import java.io.File
import java.net.URI

class BoxTest {
    private val qrFile = System.getenv("DVHUB_BOX_QR_FILE")?.let(::File)

    /** Die Box nennt im QR-Code ihre echte Netzadresse; der Test bleibt auf diesem Rechner. */
    private val lanUrl = System.getenv("DVHUB_BOX_LAN_URL").orEmpty()

    @Before
    fun needsBox() = assumeTrue("DVHUB_BOX_QR_FILE nicht gesetzt", qrFile != null)

    private fun run(block: suspend CoroutineScope.() -> Unit) = runBlocking { withTimeout(90_000, block) }

    private suspend fun pair(name: String, viaLan: Boolean): Pair<LinkCredentials, LinkSigner> {
        var text = ""
        while (text.isEmpty() || text == lastQr) {
            delay(200)
            text = qrFile!!.takeIf { it.exists() }?.readText()?.trim().orEmpty()
        }
        lastQr = text
        val payload = PairPayload.parse(text)
        val relay = payload.relay!!
        for (url in listOf(relay, lanUrl)) check(URI(url).host == "127.0.0.1") { "nur localhost" }
        val signer = SoftwareSigner.generate()
        var code = ""
        val creds = pairDevice(payload, signer, name, "JVM", if (viaLan) lanUrl else relay) { code = it }
        assertEquals("Vergleichscode", File("${qrFile!!.path}.code").readText().trim(), code)
        assertNotNull(verifyTicket(creds.ticket))
        return creds.copy(lan = listOf(lanUrl)) to signer
    }

    private fun LinkCredentials.route(kind: LinkRoute.Kind) = routes.first { it.kind == kind }

    @Test
    fun readOnlyDeviceReadsButNeverSwitches() = run {
        val (creds, signer) = pair("Nur lesen", viaLan = true)
        assertEquals(listOf("read"), creds.perms)
        for (kind in listOf(LinkRoute.Kind.LAN, LinkRoute.Kind.RELAY)) {
            val conn = DeviceConnection.connect(creds, signer, creds.route(kind))
            val welcome = conn.events.filterIsInstance<LinkEvent.Connected>().first().welcome
            assertNotNull(verifyTicket(welcome["ticket"]))
            assertEquals(if (kind == LinkRoute.Kind.LAN) "lan" else "remote", welcome["via"].string)
            val status = conn.request("GET", "/api/status")
            assertEquals(200, status.status)
            assertNotNull(status.body.obj)
            assertEquals(403, conn.request("GET", "/api/config").status)
            val stop = conn.request("POST", "/api/control/stop", jsonOf())
            assertEquals(403, stop.status)
            assertEquals("control_not_allowed", stop.body["error"].string)
            // Unbekannter Pfad: `forbidden` auch bei „Nur anzeigen“, also kein Beleg für ein altes DVhub.
            val unknown = conn.request("POST", "/api/ev/preview", jsonOf())
            assertEquals(403, unknown.status)
            assertEquals("forbidden", unknown.body["error"].string)
            val delete = conn.request("DELETE", "/api/ev")
            assertEquals(405, delete.status)
            assertEquals("method_not_allowed", delete.body["error"].string)
            conn.close()
        }
    }

    @Test
    fun controlDeviceTriggersAndReleasesEmergencyStop() = run {
        val (creds, signer) = pair("Steuern", viaLan = false)
        assertTrue(creds.canControl)
        val quick = QuickLink(creds, signer)
        try {
            val stop = quick.request("POST", "/api/control/stop", jsonOf())
            assertTrue("${stop.response.status}", ControlOutcome.from(stop.response).applied)
            assertEquals(true, stop.after?.status?.emergencyStop)
        } finally {
            val resume = quick.request("POST", "/api/control/resume", jsonOf())
            assertTrue(ControlOutcome.from(resume.response).applied)
            assertEquals(false, resume.after?.status?.emergencyStop)
        }
        val config = quick.request("POST", "/api/config", jsonOf())
        assertEquals(403, config.response.status)
        assertEquals("forbidden", config.response.body["error"].string)
    }

    @Test
    fun liveStatusInventsNoValuesWithoutInverter() = run {
        val (creds, signer) = pair("Nur lesen", viaLan = false)
        val conn = DeviceConnection.connect(creds, signer, creds.route(LinkRoute.Kind.RELAY))
        conn.subscribe(true, 1000)
        val raw = conn.events.filterIsInstance<LinkEvent.Live>().first().status
        val live = LiveStatus.from(raw)!!
        // Es hängt kein Wechselrichter dran: Was die Box als null meldet, bleibt leer und wird nie 0.
        assertEquals(raw["soc"].double, live.soc)
        assertEquals(raw["pvTotalW"].double, live.pvTotalW)
        assertEquals(raw["loadW"].double, live.loadW)
        conn.close()
    }

    private companion object {
        var lastQr = ""
    }
}
