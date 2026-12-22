// Markt und Nachrichten: Quelle, Zwischenspeicher und Abruf. Wie DemoModeTests.swift. Der Abruf
// selbst läuft nur gegen einen Server auf 127.0.0.1.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.demo.DemoMarket
import capital.bikinibottom.dvhub.plant.demo.DemoWorld
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonElement
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.net.URLDecoder
import java.nio.file.Files
import java.time.Instant
import java.util.Collections
import kotlin.concurrent.thread

@OptIn(ExperimentalCoroutinesApi::class)
class OnlineTest {
    private var now = Instant.parse("2026-12-22T09:00:00Z")

    private class Source(
        override val id: String, override val caches: Boolean = false, override val isSample: Boolean = false,
        val answer: suspend (String, Map<String, String>) -> JsonElement,
    ) : OnlineSource {
        val asked = ArrayList<String>()
        override suspend fun get(path: String, query: Map<String, String>): JsonElement {
            asked += path
            return answer(path, query)
        }
    }

    private class Cache : OnlineCache {
        val stored = HashMap<String, Pair<JsonElement, Instant>>()
        override fun load(name: String) = stored[name]
        override fun save(name: String, value: JsonElement) { stored[name] = value to Instant.parse("2026-12-22T09:00:00Z") }
    }

    private class Bookmarks : NewsBookmarks {
        val seen = HashMap<String, Instant>()
        override fun load(source: String) = seen[source]
        override fun save(source: String, at: Instant) { seen[source] = at }
    }

    private fun prices(eurMwh: Double): JsonElement {
        val start = MarketTime.startOfDay(now)
        return jsonOf("data" to (0 until 96).map { jsonOf("ts" to start.plusSeconds(it * 900L).toString(), "price" to eurMwh, "resolution" to "15min") })
    }

    private fun item(n: Int, at: Instant) =
        jsonOf("title" to "Meldung $n", "excerpt" to "", "link" to "https://example.org/$n", "source_name" to "Quelle", "published_at" to at.toString())

    // ── Quelle wechseln ─────────────────────────────────────────────────────

    @Test
    fun switchingTheSourceNeverMixesAnswers() = runTest {
        val late = CompletableDeferred<Unit>()
        val slow = Source("live") { path, _ -> late.await(); if (path == "api/prices") prices(100.0) else throw OnlineException.Status(404) }
        val fast = Source("demo", isSample = true) { path, _ -> if (path == "api/prices") prices(500.0) else throw OnlineException.Status(404) }
        val market = MarketStore(Cache()) { now }
        market.use(slow)
        backgroundScope.launch { market.refresh() }
        runCurrent()
        assertTrue(market.state.value.loading)
        market.use(fast)
        assertFalse("die neue Quelle kann sofort laden", market.state.value.loading)
        market.refresh()
        late.complete(Unit)
        runCurrent()
        val s = market.state.value
        assertEquals("die späte Antwort der alten Quelle überschreibt nichts", 50.0, s.prices.first().ctKwh, 1e-9)
        assertTrue(s.isSample)
        assertFalse(s.loading)
        market.use(null)
        assertEquals(MarketState(), market.state.value)
    }

    @Test
    fun lastGoodPricesStayWhenDvhubOnlineIsAway() = runTest {
        val cache = Cache().apply { stored["prices"] = prices(80.0) to now.minusSeconds(3600) }
        val market = MarketStore(cache) { now }
        val away = Source("live", caches = true) { _, _ -> throw java.io.IOException("weg") }
        market.use(away)
        assertEquals("sofort aus dem Speicher", 96, market.state.value.prices.size)
        market.refresh()
        assertEquals(96, market.state.value.prices.size)
        assertEquals("dvhub.online ist gerade nicht erreichbar.", market.state.value.priceError)
        assertEquals(now.minusSeconds(3600), market.state.value.pricesAt)
    }

    @Test
    fun demoNeverTouchesTheCacheOfRealPrices() = runTest {
        val real = prices(80.0) to now
        val cache = Cache().apply { stored["prices"] = real }
        val market = MarketStore(cache) { now }
        market.use(DemoOnline(DemoMarket(DemoWorld(MarketTime.zone, now))) { now })
        assertTrue(market.state.value.prices.isEmpty())
        market.refresh()
        assertTrue(market.state.value.upcoming(now).size >= 2 * 96)
        assertTrue(market.state.value.days(now).any { !it.isFixed })
        assertEquals(mapOf("prices" to real), cache.stored)
    }

    @Test
    fun pricesAreFetchedAgainOnlyWhenOldOrForced() = runTest {
        val source = Source("live") { path, _ -> if (path == "api/prices") prices(80.0) else jsonOf("days" to emptyList<Any>()) }
        val market = MarketStore(Cache()) { now }
        market.use(source)
        market.refresh()
        market.refresh()
        assertEquals(listOf("api/prices", "v1/residual-load/outlook"), source.asked)
        now = now.plusSeconds(601)
        market.refresh()
        assertEquals("die Prognose hält länger", 3, source.asked.size)
        market.refresh(force = true)
        assertEquals(5, source.asked.size)
    }

    // ── Nachrichten ─────────────────────────────────────────────────────────

    @Test
    fun eachSourceHasItsOwnBookmark() = runTest {
        val first = now.minusSeconds(7200)
        var items = listOf(item(1, first))
        val live = Source("live") { _, _ -> jsonOf("items" to items, "total" to items.size) }
        val demo = Source("demo") { _, _ -> jsonOf("items" to listOf(item(9, now)), "total" to 1) }
        val marks = Bookmarks()
        val news = NewsStore(Cache(), marks) { now }
        news.use(live)
        news.refresh()
        assertEquals("beim ersten Laden gilt alles als gesehen", 0, news.state.value.unseenCount)
        items = listOf(item(2, now), item(1, first))
        news.refresh(force = true)
        assertEquals(1, news.state.value.unseenCount)
        news.use(demo)
        news.refresh()
        news.markSeen()
        assertEquals("die Demo verschiebt das Lesezeichen der echten nicht", first, marks.seen["live"])
        news.use(live)
        news.refresh()
        assertEquals(1, news.state.value.unseenCount)
        news.markSeen()
        assertEquals(0, news.state.value.unseenCount)
    }

    @Test
    fun olderNewsAreAppendedOnceAndPagingEnds() = runTest {
        val source = Source("live") { _, q ->
            // Die Quelle nennt mehr, als sie liefert: Ab der zweiten Seite kommt nur Bekanntes.
            val page = if (q["offset"] == "0") (1..30) else (25..35)
            jsonOf("items" to page.map { item(it, now) }, "total" to 100)
        }
        val news = NewsStore(Cache(), Bookmarks()) { now }
        news.use(source)
        news.refresh()
        news.loadMore()
        assertEquals((1..35).map { "https://example.org/$it" }, news.state.value.items.map { it.id })
        news.loadMore()
        assertFalse("kommt nichts Neues, ist Schluss", news.state.value.hasMore)
        val asked = source.asked.size
        news.loadMore()
        assertEquals(asked, source.asked.size)
    }

    // ── Abruf ───────────────────────────────────────────────────────────────

    @Test
    fun requestsCarryNothingPersonalAndBadAnswersAreErrors() = runBlocking {
        val server = ServerSocket(0, 10, InetAddress.getLoopbackAddress())
        val headers = Collections.synchronizedList(ArrayList<List<String>>())
        val serving = thread(isDaemon = true) {
            while (true) {
                try {
                    server.accept().use { client ->
                        val head = client.getInputStream().bufferedReader().lineSequence().takeWhile { it.isNotEmpty() }.toList()
                        headers += head.drop(1)
                        val target = head.first().split(" ")[1]
                        val body = when (target.substringBefore("?")) {
                            "/api/ok" -> """{"echo":"${URLDecoder.decode(target.substringAfter("?"), "UTF-8")}"}"""
                            "/api/huge" -> "x".repeat(3 * 1024 * 1024)
                            "/api/html" -> "<html>"
                            else -> ""
                        }
                        val status = if (target == "/api/down") "503 Weg" else "200 OK"
                        client.getOutputStream().write(
                            "HTTP/1.1 $status\r\nSet-Cookie: id=1\r\nContent-Length: ${body.length}\r\nConnection: close\r\n\r\n$body".toByteArray(),
                        )
                    }
                } catch (_: java.io.IOException) {
                    // Die App hat abgebrochen, oder der Test ist zu Ende.
                    if (server.isClosed) return@thread
                }
            }
        }
        try {
            val online = LiveOnline("http://127.0.0.1:${server.localPort}")
            repeat(2) { assertEquals("a=1+2", online.get("api/ok", mapOf("a" to "1+2"))["echo"].string) }
            for (h in headers) {
                assertTrue("keine Cookies: $h", h.none { it.startsWith("Cookie", ignoreCase = true) })
                assertTrue("$h", "User-Agent: DVhub-Android" in h)
            }
            suspend fun failure(path: String): String = try {
                online.get(path)
                "keiner"
            } catch (e: OnlineException) {
                onlineMessage(e)
            }
            assertEquals("dvhub.online antwortet mit HTTP 503.", failure("api/down"))
            assertEquals("Unerwartete Antwort von dvhub.online.", failure("api/html"))
            assertEquals("zu groß", "Unerwartete Antwort von dvhub.online.", failure("api/huge"))
        } finally {
            server.close()
            serving.join(5_000)
        }
        try {
            LiveOnline("http://127.0.0.1:${server.localPort}").get("api/ok")
            fail()
        } catch (e: java.io.IOException) {
            assertEquals("dvhub.online ist gerade nicht erreichbar.", onlineMessage(e))
        }
    }

    @Test
    fun fileCacheKeepsTheLastAnswerAndSurvivesRubbish() {
        val dir = Files.createTempDirectory("online").toFile()
        val cache = FileOnlineCache(dir)
        assertNull(cache.load("news"))
        cache.save("news", jsonOf("a" to "ä"))
        assertEquals("ä", cache.load("news")!!.first["a"].string)
        assertNotNull(cache.load("news")!!.second)
        File(dir, "online-news.json").writeText("{halb")
        assertNull(cache.load("news"))
        assertEquals(listOf("online-news.json"), dir.list()!!.toList())
        dir.deleteRecursively()
    }
}
