// Antwortformen von dvhub.online (abgerufen 13.11.2026, gekürzt): Preise, Preisprognose und
// Nachrichten. Wie MarketTests.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class MarketTest {
    private fun quarters(start: Instant, count: Int, ct: (Int) -> Double) = List(count) { i ->
        PricePoint(start.plusSeconds(i * 900L), start.plusSeconds((i + 1) * 900L), ctKwh = ct(i))
    }

    @Test
    fun onlinePricesSortDedupeAndConvertToCt() {
        val p = OnlinePrices.parse(
            parsed(
                """
                {"zone":"DE-LU","count":4,"data":[
                  {"ts":"2026-11-13T00:15:00.000Z","price":143.92,"resolution":"15min"},
                  {"ts":"2026-11-13T00:00:00.000Z","price":147.14,"resolution":"15min"},
                  {"ts":"2026-11-13T00:15:00.000Z","price":143.92,"resolution":"15min"},
                  {"ts":"2026-11-13T00:30:00.000Z","price":-12.5,"resolution":"15min"},
                  {"ts":"kaputt","price":1}]}
                """,
            ),
        )
        assertEquals(3, p.size)
        assertClose(14.714, p[0].ctKwh)
        assertClose(-1.25, p[2].ctKwh)
        assertClose(900.0, p[2].seconds)
        assertTrue(OnlinePrices.parse(jsonOf()).isEmpty())
    }

    @Test
    fun marketDayFollowsGermanTimeNotDeviceZone() {
        // 23:00 UTC am 12.11. ist in Deutschland (Winterzeit) schon der 13.11.
        val t = iso("2026-11-12T23:00:00Z")
        assertEquals("2026-11-13", MarketTime.key(t))
        assertEquals(t, MarketTime.day("2026-11-13"))
        assertNull(MarketTime.day("2026-11"))
        assertNull(MarketTime.day("2026-02-30"))
        // Zeitumstellung: 25 bzw. 23 Stunden.
        val autumn = MarketTime.day("2026-10-25")!!
        assertClose(25 * 3600.0, secondsBetween(autumn, MarketTime.dayEnd(autumn)))
        val spring = MarketTime.day("2026-03-29")!!
        assertClose(23 * 3600.0, secondsBetween(spring, MarketTime.dayEnd(spring)))
        assertClose(24 * 3600.0, secondsBetween(t, MarketTime.dayEnd(t)))
        val points = quarters(t.minusSeconds(3600), 8) { it.toDouble() }
        assertEquals(listOf(4.0, 5.0, 6.0, 7.0), OnlinePrices.day(points, t).map { it.ctKwh })
    }

    @Test
    fun cheapestAndDearestWindow() {
        val t = iso("2026-11-13T00:00:00Z")
        val prices = listOf(9.0, 8.0, 2.0, 1.0, 1.0, 2.0, 9.0, 12.0, 12.0, 12.0, 12.0, 3.0)
        val points = quarters(t, prices.size) { prices[it] }
        val cheap = OnlinePrices.window(points, hours = 1.0, cheapest = true)!!
        assertEquals(t.plusSeconds(2 * 900L), cheap.start)
        assertClose(1.5, cheap.averageCt)
        val dear = OnlinePrices.window(points, hours = 1.0, cheapest = false)!!
        assertEquals(t.plusSeconds(7 * 900L), dear.start)
        assertClose(12.0, dear.averageCt)
        assertNull(OnlinePrices.window(points.take(2), hours = 1.0, cheapest = true))
    }

    private val outlookJson = """
    {"area":"DE","issued_at":"2026-11-13T20:15:00.002349Z","stale":false,"model_version":"rl-1.2.0",
     "weather_run_utc":"2026-11-13T12:00:00Z","method":"Wetter → Residuallast","disclaimer":"ohne Gewähr",
     "classification_rule":"teuer/günstig …","units":{"power":"GW","price":"EUR/MWh"},
     "days":[
       {"date":"2026-11-16","hours":24,"lead_days":2,"wind_gw_mean":12.5,"solar_gw_mean":2,
        "price_eur_mwh":{"p10":220,"p50":270.5,"p90":330,"max_hour_p50":340,"min_hour_p50":190},
        "classification":{"p20":160,"p80":260,"class":"teuer"},
        "residual_load_gw":{"max":52.2,"min":30.2,"mean":44.6},"backtest_mae_eur_mwh":20},
       {"date":"2026-11-15","hours":24,"lead_days":1,"wind_gw_mean":29.1,"solar_gw_mean":3,
        "price_eur_mwh":{"p10":141.2,"p50":175.1,"p90":216.2,"max_hour_p50":221.6,"min_hour_p50":134.7},
        "classification":{"p20":157.76,"p80":265.1,"class":"normal"},
        "residual_load_gw":{"max":25.2,"min":9.2,"mean":18.6},"backtest_mae_eur_mwh":18.1}],
     "hours":[
       {"ts":"2026-11-14T23:00:00Z","load_gw":47.71,"wind_gw":22.52,"solar_gw":0,"lead_days":1,
        "price_eur_mwh":{"p10":166.2,"p50":200.1,"p90":241.2},"residual_load_gw":25.19},
       {"ts":"2026-11-15T00:00:00Z","load_gw":46,"wind_gw":23,"solar_gw":0,"lead_days":1,
        "price_eur_mwh":{"p10":100,"p50":120,"p90":150},"residual_load_gw":23},
       {"ts":"2026-11-15T01:00:00Z","load_gw":45,"wind_gw":24,"solar_gw":0,"lead_days":1,
        "price_eur_mwh":{"p10":90,"p50":110,"p90":140},"residual_load_gw":21}],
     "known_days":[
       {"date":"2026-11-14","hours":[{"ts":"2026-11-13T23:00:00Z","price_eur_mwh":146.28},{"ts":"2026-11-14T00:00:00Z","price_eur_mwh":150}],
        "price_eur_mwh":{"mean":197.72,"min":146.28,"max":263.37},
        "earlier_forecast":{"lead_days":1,"price_eur_mwh":{"p50":147.8},"classification":{"p20":160.38,"p80":265.1,"class":"guenstig"},
          "hours":[{"ts":"2026-11-13T23:00:00Z","p10":92.7,"p50":123.7,"p90":162.9}]}}],
     "explorativ":{"darius":{"label":"Nachbau …, explorativ","rule":"Ampel …","days":[
       {"date":"2026-11-15","ampel":"guenstig","hours":24,"lead_days":1,"rl_peak_gw":20.28,"price_mean_eur_mwh":111.2},
       {"date":"2026-11-16","ampel":"erhoeht","hours":24,"lead_days":2,"rl_peak_gw":44.1,"price_mean_eur_mwh":260.18}]}},
     "sources":[{"url":"https://www.ecmwf.int/en/forecasts/datasets/open-data","name":"ECMWF Open Data","license":"CC BY 4.0"}]}
    """

    private val outlook = ResidualOutlook.from(parsed(outlookJson))!!

    @Test
    fun outlookDaysBandClassificationAndHours() {
        val o = outlook
        assertEquals(listOf("2026-11-15", "2026-11-16"), o.days.map { it.key }) // sortiert
        val d = o.days[0]
        assertClose(17.51, d.band.p50)
        assertClose(14.12, d.band.p10)
        assertEquals(PriceClass.NORMAL, d.priceClass)
        assertClose(26.51, d.p80Ct)
        assertClose(18.6, d.residualMeanGw)
        assertClose(1.81, d.backtestMaeCt)
        assertEquals("2026-11-16", o.nextExpensiveDay?.key)
        assertNull(o.nextCheapDay)
        // Ausgabezeit mit Mikrosekunden wird gelesen.
        assertClose(0.0, secondsBetween(iso("2026-11-13T20:15:00Z"), o.issuedAt!!), tolerance = 0.01)
        assertFalse(o.isStale(iso("2026-11-14T10:00:00Z")))
        assertTrue(o.isStale(iso("2026-11-14T15:00:00Z")))
        // Feste Stunden zuerst, dann Prognose. Die feste Stunde trägt die frühere Prognose.
        assertEquals(5, o.hours.size)
        assertClose(14.628, o.hours[0].knownCt)
        assertClose(12.37, o.hours[0].earlierP50Ct)
        assertNull(o.hours[0].band)
        assertClose(20.01, o.hours[2].band?.p50)
        assertClose(25.19, o.hours[2].residualGw)
        // 23:00 UTC gehört zum deutschen 15.11.
        assertEquals(3, o.hoursOf("2026-11-15").size)
        assertClose(11.0, o.extremeHours("2026-11-15", count = 1, cheapest = true).first().ct)
        assertClose(20.01, o.extremeHours("2026-11-15", count = 1, cheapest = false).first().ct)
        val k = o.knownDays.first()
        assertClose(19.772, k.meanCt)
        assertEquals(PriceClass.CHEAP, k.earlierClass)
        assertClose(14.78, k.earlierP50Ct)
        // Lage im üblichen Bereich (P20 15,776 / P80 26,51 ct): 0 = P20, 1 = P80.
        assertClose(0.0, o.position(15.776))
        assertClose(1.0, o.position(26.51))
        assertClose((17.51 - 15.776) / (26.51 - 15.776), o.position(17.51, o.days[0]))
        // Schwellen des Tages selbst (zweiter Tag: P20 16 / P80 26 ct), nicht die des ersten.
        assertClose(0.5, o.position(21.0, o.days[1]))
        assertTrue(o.position(12.0)!! < 0)
        assertTrue(o.position(30.0)!! > 1)
        assertEquals("CC BY 4.0", o.sources.first().license)
    }

    /**
     * Ohne /api/prices bekommt das Diagramm die festen Stunden der Prognose-Antwort. Tagesmittel
     * und Spanne bleiben die Tageswerte des Servers.
     */
    @Test
    fun marketDaysFallBackToKnownHoursButKeepServerDayValues() {
        val today = MarketTime.day("2026-11-14")!!
        val tomorrow = MarketTime.day("2026-11-15")!!
        val days = MarketDay.build(today, tomorrow, { emptyList() }, outlook)
        assertEquals(listOf("2026-11-14", "2026-11-15", "2026-11-16"), days.map { it.key })
        val d = days[0]
        assertTrue(d.isFixed)
        assertTrue(d.slotsAreFallback)
        assertEquals(listOf(14.628, 15.0), d.slots.map { it.ctKwh })
        assertClose(3600.0, d.slotSeconds)
        assertTrue("nur 2 von 24 Stunden", d.slotsIncomplete)
        assertClose(19.772, d.meanCt)
        assertClose(14.628, d.rangeCt?.low)
        assertClose(26.337, d.rangeCt?.high)
        assertClose((19.772 - 15.776) / (26.51 - 15.776), d.position)
        assertFalse(days[1].isFixed)
        assertClose(17.51, days[1].meanCt)

        // Mit Viertelstunden von /api/prices gelten diese.
        val q = quarters(today, 96) { (it % 4).toDouble() }
        val priced = MarketDay.build(today, tomorrow, { if (it == today) q else emptyList() }, outlook)[0]
        assertFalse(priced.slotsAreFallback)
        assertEquals(96, priced.slots.size)
        assertClose(900.0, priced.slotSeconds)
        assertClose(1.5, priced.meanCt)
    }

    /**
     * Heute und morgen stuft die Schnittstelle nicht ein. Die Ampel folgt dort derselben Regel
     * aus den Börsenpreisen, Prognosetage behalten die Einstufung der Schnittstelle.
     */
    @Test
    fun fixedDaysAreClassifiedFromExchangePrices() {
        // Schwellen wie am 14.11.2026: P20 151,21 und P80 265,1 EUR/MWh.
        val o = ResidualOutlook.from(
            parsed(
                """
                {"days":[
                  {"date":"2026-11-16","lead_days":1,"price_eur_mwh":{"p10":125.3,"p50":160.6,"p90":202.7},"classification":{"p20":151.21,"p80":265.1,"class":"normal"}},
                  {"date":"2026-11-17","lead_days":2,"price_eur_mwh":{"p10":175.6,"p50":211.3,"p90":257.2},"classification":{"p20":151.21,"p80":265.1,"class":"normal"}},
                  {"date":"2026-11-18","lead_days":3,"price_eur_mwh":{"p10":250,"p50":262,"p90":290},"classification":{"p20":151.21,"p80":265.1,"class":"teuer"}},
                  {"date":"2026-11-19","lead_days":4,"price_eur_mwh":{"p10":250,"p50":280,"p90":290},"classification":{"p20":151.21,"p80":265.1}}]}
                """,
            ),
        )
        val today = MarketTime.day("2026-11-14")!!
        val tomorrow = MarketTime.day("2026-11-15")!!
        fun build(todayCt: Double, tomorrowCt: Double, outlook: ResidualOutlook?) = MarketDay.build(
            today, tomorrow, { day -> quarters(day, 96) { if (day == today) todayCt else tomorrowCt } }, outlook,
        )
        var days = build(19.772, 13.97, o)
        assertEquals((14..19).map { "2026-11-$it" }, days.map { it.key })
        // Heute 19,8 ct: im üblichen Bereich.
        assertEquals(PriceClass.NORMAL, days[0].priceClass)
        assertTrue(days[0].classFromExchange)
        assertEquals(PriceBandZone.MIDDLE, days[0].zone)
        assertClose(15.121, days[0].p20Ct)
        assertClose(26.51, days[0].p80Ct)
        // Morgen 14,0 ct: unter P20.
        assertEquals(PriceClass.CHEAP, days[1].priceClass)
        assertTrue(days[1].classFromExchange)
        assertEquals(PriceBandZone.BELOW, days[1].zone)
        // Montag 16,06 ct: normal, aber nahe günstig (Lage 8 %).
        assertEquals(PriceClass.NORMAL, days[2].priceClass)
        assertFalse(days[2].classFromExchange)
        assertClose(0.082, days[2].position, tolerance = 0.001)
        assertEquals(PriceBandZone.LOW, days[2].zone)
        assertEquals(PriceBandZone.MIDDLE, days[3].zone)
        // Die Einstufung der Schnittstelle gilt, auch wenn die Lage (97 %) noch im Bereich liegt.
        assertEquals(PriceClass.EXPENSIVE, days[4].priceClass)
        assertEquals(PriceBandZone.HIGH, days[4].zone)
        // Prognosetag ohne Einstufung: keine selbst errechnete Ampel, nur die Lage.
        assertNull(days[5].priceClass)
        assertFalse(days[5].classFromExchange)
        assertEquals(PriceBandZone.ABOVE, days[5].zone)

        days = build(27.0, 15.2, o)
        assertEquals(PriceClass.EXPENSIVE, days[0].priceClass)
        assertEquals(PriceBandZone.ABOVE, days[0].zone)
        assertEquals(PriceClass.NORMAL, days[1].priceClass)

        // Ohne Prognose gibt es keine Schwellen: keine Ampel, keine Lage.
        val alone = build(27.0, 15.2, null)
        assertEquals(2, alone.size)
        assertNull(alone[0].priceClass)
        assertNull(alone[0].zone)
        assertFalse(alone[0].classFromExchange)
    }

    @Test
    fun priceBandZones() {
        val zones = listOf(
            -0.01 to PriceBandZone.BELOW, 0.0 to PriceBandZone.LOW, 0.33 to PriceBandZone.LOW,
            0.5 to PriceBandZone.MIDDLE, 0.67 to PriceBandZone.HIGH, 1.0 to PriceBandZone.HIGH,
            1.01 to PriceBandZone.ABOVE,
        )
        for ((position, zone) in zones) assertEquals(zone, PriceBandZone.at(position))
        assertEquals(PriceClass.NORMAL, PriceClass.at(0.0))
        assertEquals(PriceClass.NORMAL, PriceClass.at(1.0))
        assertEquals(PriceClass.CHEAP, PriceClass.at(-0.001))
        assertEquals(PriceClass.EXPENSIVE, PriceClass.at(1.001))
    }

    /** Liefert die Prognose-Antwort Viertelstunden, überlappen sich die Abschnitte nicht. */
    @Test
    fun fallbackSlotsFollowTimestampSpacing() {
        val t0 = iso("2026-11-14T00:00:00Z")
        val hours = List(8) { ResidualOutlook.Hour(t0.plusSeconds(it * 900L), knownCt = it.toDouble()) }
        val slots = MarketDay.fallbackSlots(hours)
        assertEquals(8, slots.size)
        assertTrue(slots.all { it.seconds == 900.0 })
        // Ein Abstand von 30 Minuten ist eine Lücke, ein einzelner oder stündlicher Wert eine Stunde.
        fun lengths(vararg picked: Int) = MarketDay.fallbackSlots(picked.map(hours::get)).map { it.seconds }
        assertEquals(listOf(900.0, 900.0), lengths(0, 2))
        assertEquals(listOf(900.0, 900.0), lengths(0, 3))
        assertEquals(listOf(3600.0, 3600.0), lengths(0, 4))
        assertEquals(listOf(3600.0), lengths(0))
    }

    /** Ersatzpreise ab Tagesbeginn. `drop` sind die fehlenden Abschnitte. */
    private fun fallbackDay(key: String, minutes: Long, drop: Set<Int> = emptySet()): MarketDay {
        val start = MarketTime.day(key)!!
        val count = (secondsBetween(start, MarketTime.dayEnd(start)) / (minutes * 60)).toInt()
        val hours = (0 until count).filter { it !in drop }
            .map { ResidualOutlook.Hour(start.plusSeconds(it * minutes * 60), knownCt = 1.0) }
        return MarketDay(key, start, slots = MarketDay.fallbackSlots(hours), slotsAreFallback = true)
    }

    @Test
    fun missingPricesAreMeasuredAgainstTheRealDay() {
        val wrong = ArrayList<String>()
        fun check(where: String, day: MarketDay, incomplete: Boolean) {
            if (day.slotsIncomplete != incomplete) wrong += where
        }
        for ((key, hours) in listOf("2026-03-29" to 23, "2026-11-14" to 24, "2026-10-25" to 25)) {
            for (minutes in listOf(60L, 15L)) {
                val count = (hours * 60 / minutes).toInt()
                val where = "$key, $hours h, $minutes min"
                val full = fallbackDay(key, minutes)
                assertEquals(where, count, full.slots.size)
                check("$where: vollständig", full, false)
                for (missing in listOf(0, 2, count / 2, count - 1)) {
                    check("$where: Abschnitt $missing fehlt", fallbackDay(key, minutes, setOf(missing)), true)
                }
                check("$where: zwei fehlen", fallbackDay(key, minutes, setOf(1, count - 2)), true)
                val everySecond = (0 until count).filter { it % 2 == 1 }.toSet()
                check("$where: jeder zweite fehlt", fallbackDay(key, minutes, everySecond), true)
                check("$where: nur Ersatzpreise zählen", full.copy(slots = full.slots.drop(1), slotsAreFallback = false), false)
            }
        }
        // Ein letzter Abschnitt über Mitternacht hinaus gleicht keine Lücke aus.
        val full = fallbackDay("2026-11-14", 60)
        val late = full.slots.last().let { it.copy(end = it.end.plusSeconds(3600)) }
        check("über Mitternacht hinaus", full.copy(slots = full.slots.drop(1).dropLast(1) + late), true)
        assertEquals("", wrong.joinToString("\n"))
    }

    @Test
    fun outlookRejectsForeignShapes() {
        assertNull(ResidualOutlook.from(jsonOf("error" to "nope")))
        assertNull(ResidualOutlook.from(json("text")))
        // Eine unbekannte Einstufung bleibt null, der Tag bleibt. Ein fehlender Vorlauf wird nicht 0.
        val o = ResidualOutlook.from(
            parsed("""{"days":[{"date":"2026-11-15","price_eur_mwh":{"p50":100},"classification":{"class":"neu"}}]}"""),
        )!!
        assertEquals(1, o.days.size)
        assertNull(o.days[0].priceClass)
        assertNull(o.days[0].leadDays)
        assertClose(10.0, o.days[0].band.p10)
        assertNull("ohne Schwellen keine Lage", o.position(10.0))
        assertTrue("ohne Ausgabezeit überholt", o.isStale(iso("2026-11-15T00:00:00Z")))
    }

    @Test
    fun newsCleansTextAndDropsUnsafeLinks() {
        val p = NewsPage.from(
            parsed(
                """
                {"available":true,"total":4541,"limit":4,"offset":8,"items":[
                  {"title":"Speicher &amp; Netz: <b>neue</b>  Regeln","excerpt":"Kurz&nbsp;gesagt","link":"https://www.pv-magazine.de/a","source_name":"pv magazine","published_at":"2026-11-13T17:44:30.000Z","image":"http://unsicher.example/b.jpg"},
                  {"title":"Doppelt","excerpt":"","link":"https://www.pv-magazine.de/a","source_name":"pv magazine","published_at":null,"image":null},
                  {"title":"Unsicher","excerpt":"","link":"http://example.org/x","source_name":"x"},
                  {"title":"Skript","excerpt":"","link":"javascript:alert(1)","source_name":"x"},
                  {"title":"Gleich","excerpt":"Gleich","link":"https://example.org/y","source_name":"y","image":"https://example.org/y.jpg"}]}
                """,
            ),
        )!!
        assertEquals(4541, p.total)
        assertEquals(8, p.offset)
        // http-Artikel bleiben, javascript:, data: und Ähnliches fallen weg.
        assertEquals(listOf("Speicher & Netz: neue Regeln", "Unsicher", "Gleich"), p.items.map { it.title })
        assertEquals("Kurz gesagt", p.items[0].excerpt)
        assertNull("http-Bild wird nicht geladen", p.items[0].imageUrl)
        assertEquals(iso("2026-11-13T17:44:30Z"), p.items[0].publishedAt)
        assertNotNull(p.items[1].linkUrl)
        assertNull(p.items[1].imageUrl)
        assertEquals("Auszug = Titel → leer", "", p.items[2].excerpt)
        assertNotNull(p.items[2].imageUrl)
        assertNull(NewsPage.from(jsonOf("error" to "x")))
        // Doppelt maskierter Text bleibt Text und wird nicht zu einem Tag.
        assertEquals("A&lt;b&gt; & B", NewsPage.clean("A&amp;lt;b&amp;gt; &amp; B"))
        assertEquals("A B", NewsPage.clean(" A\u00a0\n B "))
    }

    @Test
    fun onlyWebAddressesWithAHostAreOpened() {
        for (good in listOf("https://a.de", "HTTP://a.de:8080/x?y=1#z", " https://a.de/ü?q=a|b ", "http://[2001:db8::1]/")) {
            assertEquals(good.trim(), NewsItem.webUrl(good))
        }
        val bad = listOf("", "https://", "https:///x", "ftp://a.de", "//a.de", "data:text/html,x", "https://a.de\\@b.de/", "https://a.de/\nx")
        for (text in bad) assertNull(text, NewsItem.webUrl(text))
    }
}
