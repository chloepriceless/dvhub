// Öffentliche Daten der Demo. Die App liest sie wie die Antworten von dvhub.online, und sie
// passen zu den Preisen der Anlage. Wie DemoMarketTests.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.BERLIN
import capital.bikinibottom.dvhub.plant.MarketDay
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.NewsPage
import capital.bikinibottom.dvhub.plant.OnlinePrices
import capital.bikinibottom.dvhub.plant.PriceClass
import capital.bikinibottom.dvhub.plant.PriceSeries
import capital.bikinibottom.dvhub.plant.ResidualOutlook
import capital.bikinibottom.dvhub.plant.assertClose
import capital.bikinibottom.dvhub.plant.assertIn
import capital.bikinibottom.dvhub.plant.local
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class DemoMarketTest {
    private val start = local(2026, 11, 24, 10)
    private val now = local(2026, 11, 24, 14, 10)
    private val market = DemoMarket(DemoWorld(BERLIN, start))

    @Test
    fun pricesCoverTodayAndTomorrowInQuarterHours() {
        val today = MarketTime.startOfDay(now)
        val query = mapOf(
            "start" to today.minusSeconds(86_400).toString(),
            "end" to today.plusSeconds(2 * 86_400L).toString(),
        )
        val points = OnlinePrices.parse(market.respond("api/prices", query, now))
        assertEquals(3 * 96, points.size)
        assertTrue(points.all { it.seconds == 900.0 })
        val day = OnlinePrices.day(points, today)
        assertEquals(96, day.size)
        assertEquals("morgen steht schon fest", 96, OnlinePrices.day(points, MarketTime.dayEnd(today)).size)
        assertNotNull(PriceSeries.current(points, now))
        val stats = PriceSeries.stats(day)!!
        // Abendspitze nach 17 Uhr, Tief um die Mittagszeit.
        assertTrue("Hoch um ${stats.max.start}", stats.max.start.atZone(MarketTime.zone).hour in 17..20)
        assertTrue("Tief um ${stats.min.start}", stats.min.start.atZone(MarketTime.zone).hour in 11..15)
        assertIn(4.0..16.0, stats.average)
        // Dieselben Preise wie in der Anlage (Status der Box).
        val box = PriceSeries.fromStatus(DemoPlant(DemoState(start), BERLIN).respond("GET", "/api/status", now = now).body)
            .associateBy { it.start }
        for (p in day) assertClose(p.ctKwh, box[p.start]?.ctKwh, 0.011)
        assertEquals("available", market.respond("api/prices/tomorrow-status", now = now)["status"].string)
        assertNull(market.respond("api/irgendwas", now = now))
    }

    @Test
    fun outlookBuildsTheDayCards() {
        val outlook = ResidualOutlook.from(market.respond("v1/residual-load/outlook", now = now))!!
        assertFalse(outlook.isStale(now))
        assertEquals(listOf("2026-11-24", "2026-11-25"), outlook.knownDays.map { it.key })
        assertEquals((26..30).map { "2026-11-$it" } + listOf("2026-12-01", "2026-12-02"), outlook.days.map { it.key })
        assertEquals((2..8).toList(), outlook.days.map { it.leadDays })
        val t = outlook.thresholds()!!
        assertTrue(t.p20 < t.p80)
        assertIn(3.0..12.0, t.p20)
        assertIn(6.0..20.0, t.p80)
        for (d in outlook.days) {
            assertNotNull(d.priceClass)
            assertTrue(d.band.p10 < d.band.p50 && d.band.p50 < d.band.p90)
            assertEquals(24, outlook.hoursOf(d.key).size)
            assertTrue(outlook.hoursOf(d.key).all { it.band != null })
        }
        assertEquals(24, outlook.hoursOf("2026-11-24").size)
        assertTrue(outlook.hoursOf("2026-11-24").all { it.knownCt != null })

        // Heute, morgen und sieben Prognosetage, alle mit Lage und Ampel.
        val prices = OnlinePrices.parse(market.respond("api/prices", now = now))
        val today = MarketTime.startOfDay(now)
        val days = MarketDay.build(today, MarketTime.dayEnd(today), { OnlinePrices.day(prices, it) }, outlook)
        assertEquals(9, days.size)
        assertEquals(2, days.count { it.isFixed })
        assertTrue(days.all { it.priceClass != null && it.position != null && it.meanCt != null })
        assertEquals(96, days[0].slots.size)
        // Über vier Wochen kommen günstige, normale und teure Tage vor.
        val seen = (0L until 28L).flatMap { offset ->
            ResidualOutlook.from(market.outlook(now.plusSeconds(offset * 86_400)))!!.days.mapNotNull { it.priceClass }
        }.toSet()
        assertEquals(PriceClass.entries.toSet(), seen)
    }

    private fun news(limit: Int, offset: Int, at: Instant = now) = NewsPage.from(market.news(limit, offset, at))!!

    @Test
    fun newsAreMarkedAsExamples() {
        val page = NewsPage.from(market.respond("api/news", mapOf("limit" to "30", "offset" to "0"), now))!!
        assertEquals(8, page.items.size)
        assertEquals(8, page.total)
        assertTrue(page.available)
        assertEquals(8, page.items.map { it.id }.toSet().size)
        for (item in page.items) {
            assertTrue("als Beispiel gekennzeichnet: ${item.source}", item.source.startsWith("Beispiel"))
            assertTrue(item.title.isNotEmpty() && item.excerpt.isNotEmpty())
            assertTrue(item.linkUrl!!.startsWith("https://dvhub.online/"))
            assertNull("keine Bilder aus dem Netz", item.imageUrl)
            assertNotNull("ein Systemsymbol als Bild", item.symbolName)
            assertTrue(item.publishedAt!! <= now)
        }
        val times = page.items.map { it.publishedAt!! }
        assertEquals("neueste zuerst", times.sortedDescending(), times)
        assertTrue("mehrere Quellen für den Filter", page.items.map { it.source }.toSet().size > 1)
        // Die Zeiten bleiben, solange keine neue Meldung fällig ist. Sonst gälte jede Aktualisierung als „neu“.
        assertEquals(times, news(30, 0, now.plusSeconds(900)).items.map { it.publishedAt })
        // Blättern.
        assertTrue(news(30, 8).items.isEmpty())
        assertEquals(2, news(3, 6).items.size)
    }
}
