// Die Verbindung zur Demo-Anlage: gleiche Ereignisse und Antworten wie die echte, aber ohne
// jeden Netzzugriff. Wie DemoConnectionTests.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.QuickLink
import capital.bikinibottom.dvhub.link.SocketFactory
import capital.bikinibottom.dvhub.link.SoftwareSigner
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.keyId
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.BERLIN
import capital.bikinibottom.dvhub.plant.StatusDetail
import capital.bikinibottom.dvhub.plant.local
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.io.IOException
import java.net.Proxy
import java.net.ProxySelector
import java.net.SocketAddress
import java.net.URI
import java.time.Instant
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger

class DemoConnectionTest {
    private val start = local(2026, 11, 24, 10)

    private fun box(now: Instant = start.plusSeconds(1800), onChange: (DemoState) -> Unit = {}) =
        DemoBox(DemoState(start), BERLIN, clock = { now }, onChange = onChange)

    private fun inTime(work: suspend kotlinx.coroutines.CoroutineScope.() -> Unit) =
        runBlocking { withTimeout(60_000, work) }

    @Test
    fun connectionGreetsStreamsLiveValuesAndAnswers() = inTime {
        val conn = DemoConnection(box(), "Demo-Anlage", latencyMs = 0)
        assertEquals(LinkRoute.Kind.DEMO, conn.route.kind)
        assertTrue(conn.isSessionReady())
        conn.subscribe(live = true, intervalMs = 500)
        val events = conn.events.take(3).toList()
        val welcome = (events[0] as LinkEvent.Connected).welcome
        assertEquals(listOf("read", "control"), welcome["perms"].array?.map { it.string })
        assertEquals("Demo-Anlage", welcome["box"]["name"].string)
        // Die Begrüßung ändert die Zugangsdaten der Demo nicht (nichts zu speichern).
        val credentials = demoCredentials("Demo-Anlage")
        assertEquals(credentials, credentials.applying(welcome))
        for (event in events.drop(1)) {
            val live = event as LinkEvent.Live
            assertNotNull(parseIsoInstant(live.ts))
            assertNotNull(LiveStatus.from(live.status)?.soc)
        }

        val status = conn.request("GET", "/api/status")
        assertEquals(200, status.status)
        assertNotNull(StatusDetail.from(status.body)?.pvTotalW)
        assertEquals(ControlOutcome.Done, ControlOutcome.from(conn.request("POST", "/api/control/stop", jsonOf())))
        val items = conn.fetchMailbox()
        val merged = MailboxState().merge(items)
        assertTrue(merged.state.events.first().emergencyStop)
        conn.ackMailbox(merged.ack)
        // Dieselben Meldungen noch einmal: nichts doppelt.
        assertEquals(items.size, merged.state.merge(conn.fetchMailbox()).state.events.size)

        conn.close()
        assertFalse(conn.isSessionReady())
        try {
            conn.request("GET", "/api/status")
            fail("nach dem Schließen antwortet die Verbindung nicht mehr")
        } catch (_: LinkException.BoxOffline) {
        }
    }

    @Test
    fun closeEndsTheEventStream() = inTime {
        val conn = DemoConnection(box(), "Demo", latencyMs = 0)
        conn.subscribe(live = true, intervalMs = 500)
        val reader = async { conn.events.toList() }
        delay(50)
        conn.close()
        conn.close()
        val events = reader.await()
        assertEquals("der Strom endet mit „geschlossen“ ohne Fehler", LinkEvent.Closed(null), events.last())
        assertEquals(1, events.count { it is LinkEvent.Closed })
    }

    @Test
    fun changesAreReportedForSavingAndReadsAreNot() = inTime {
        val saved = CopyOnWriteArrayList<DemoState>()
        val box = box(onChange = { saved += it })
        box.request("GET", "/api/status")
        box.request("GET", "/api/ev")
        box.status()
        assertEquals("Lesen ändert nichts", 0, saved.size)
        box.request("POST", "/api/control/stop", jsonOf())
        box.request("POST", "/api/control/stop", jsonOf())
        assertEquals("nur die Änderung wird gemeldet", 1, saved.size)
        assertTrue(saved[0].emergencyStop)
        // Mit dem gespeicherten Zustand geht es genauso weiter.
        val restored = DemoBox(DemoState.fromJson(saved[0].toJson())!!, BERLIN, clock = { start })
        assertEquals(true, LiveStatus.from(restored.status())?.emergencyStop)
    }

    /** Fragt Java bei jeder Verbindung (HTTP und Socket), über welchen Proxy sie gehen soll. */
    private class NetworkSpy : ProxySelector() {
        val targets = CopyOnWriteArrayList<URI>()

        override fun select(uri: URI): List<Proxy> {
            targets += uri
            return listOf(Proxy.NO_PROXY)
        }

        override fun connectFailed(uri: URI, address: SocketAddress, e: IOException) = Unit
    }

    /**
     * Die Demo öffnet weder eine HTTP- noch eine Socket-Verbindung. Auch auf dem echten Weg
     * führen ihre Zugangsdaten nirgends hin.
     */
    @Test
    fun demoNeverTouchesTheNetwork() = inTime {
        val before = ProxySelector.getDefault()
        val spy = NetworkSpy()
        ProxySelector.setDefault(spy)
        try {
            useEverything()
            assertEquals("die Demo hat das Netz angefasst", emptyList<URI>(), spy.targets.toList())
            // Gegenprobe: Der Wächter sieht eine Verbindung wirklich (Port 9 am eigenen Rechner, niemand hört zu).
            try {
                URI("http://127.0.0.1:9/").toURL().openConnection().apply { connectTimeout = 500 }.connect()
            } catch (_: IOException) {
            }
            assertEquals(1, spy.targets.size)
        } finally {
            ProxySelector.setDefault(before)
        }

        // Die Demo-Anlage in der Liste trägt keinen Weg, kein Ticket und keinen Schlüssel.
        val credentials = demoCredentials("Demo-Anlage")
        assertTrue(credentials.isDemo)
        assertTrue(credentials.routes.isEmpty())
        assertNull(credentials.relay)
        assertNull(credentials.keyRef)
        assertTrue(credentials.canControl)
        assertNotEquals("keine echte Kennung kann „demo“ heißen", DemoPlant.BOX_ID.length, keyId(ByteArray(65) { 4 }).length)
        // Selbst wer damit den echten Weg ginge, bekäme keinen Socket.
        val sockets = AtomicInteger()
        val factory = SocketFactory { _, _ ->
            sockets.incrementAndGet()
            throw LinkException.NetworkUnavailable()
        }
        try {
            QuickLink(credentials, SoftwareSigner.generate(), socketFactory = factory).snapshot()
            fail("ohne Weg keine Verbindung")
        } catch (_: LinkException.BoxOffline) {
        }
        assertEquals(0, sockets.get())
    }

    private suspend fun useEverything() {
        val box = box()
        val conn = DemoConnection(box, "Demo-Anlage", latencyMs = 0)
        conn.subscribe(live = true, intervalMs = 500)
        val history = "/api/history/summary?date=2026-11-24&lean=1&view="
        val reads = listOf("day", "week", "month", "year").map { history + it } + listOf(
            "/api/status", "/api/price/outlook", "/api/telemetry/series?keys=pv_total_w,battery_soc_pct&maxResolution=300",
            "/api/eos/plan?rows=192", "/api/schedule", "/api/schedule/automation/config", "/api/ev",
            "/api/integrations/health", "/api/integrations/dataflow", "/api/eos/status", "/api/vpn/status", "/api/devices",
            "/api/victron/devices", "/api/feed-in-cap/status", "/api/storage/status", "/api/mobile-link/integrations",
        )
        for (path in reads) assertEquals(path, 200, conn.request("GET", path).status)
        val writes = listOf(
            "/api/control/stop" to jsonOf(), "/api/control/resume" to jsonOf(),
            "/api/schedule/config" to jsonOf("defaultGridSetpointW" to -80),
            "/api/schedule/automation/config" to jsonOf("enabled" to true),
            "/api/schedule/automation/replan" to jsonOf(),
            "/api/ev" to jsonOf("optimizeEv" to false),
            "/api/ev/override" to jsonOf("kind" to "charge", "powerW" to 7000),
        )
        for ((path, body) in writes) assertEquals(path, 200, conn.request("POST", path, body).status)
        assertEquals(200, conn.request("DELETE", "/api/ev/override").status)
        conn.fetchMailbox()
        val market = DemoMarket(box.world)
        for (path in listOf("api/prices", "api/prices/tomorrow-status", "v1/residual-load/outlook", "api/news")) {
            assertNotNull(path, market.respond(path, now = start))
        }
        conn.close()
    }

    /** Auch im übersetzten Code der Demo kommt keine Netzklasse und kein Weg zur echten Anlage vor. */
    @Test
    fun demoCodeRefersToNoNetworkClass() {
        val classes = File(DemoBox::class.java.protectionDomain.codeSource.location.toURI())
            .walk().filter { it.extension == "class" && "/plant/demo/" in it.path }.toList()
        assertTrue("übersetzte Klassen gefunden: ${classes.size}", classes.size > 10)
        val forbidden = listOf(
            "okhttp3/", "javax/net/", "java/net/http/", "java/net/Socket", "java/net/URLConnection", "java/net/HttpURL",
            "java/net/URL;", "java/nio/channels/", "link/DeviceConnection", "link/QuickLink", "link/OkHttp", "link/LinkSocket",
        )
        for (file in classes) {
            val code = file.readBytes().toString(Charsets.ISO_8859_1)
            assertEquals(file.name, emptyList<String>(), forbidden.filter { it in code })
        }
    }
}
