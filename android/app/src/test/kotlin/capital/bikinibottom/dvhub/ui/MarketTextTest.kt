package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.core.Connection
import capital.bikinibottom.dvhub.core.NewsState
import capital.bikinibottom.dvhub.core.PlantExtras
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.EnergySlot
import capital.bikinibottom.dvhub.plant.ImportOutlook
import capital.bikinibottom.dvhub.plant.MarketDay
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.NewsItem
import capital.bikinibottom.dvhub.plant.PriceClass
import capital.bikinibottom.dvhub.plant.PricePoint
import capital.bikinibottom.dvhub.plant.TariffPoint
import capital.bikinibottom.dvhub.ui.market.MarketText
import capital.bikinibottom.dvhub.ui.market.PriceEnergyReading
import capital.bikinibottom.dvhub.ui.market.energyNote
import capital.bikinibottom.dvhub.ui.market.energyOf
import capital.bikinibottom.dvhub.ui.market.importNote
import capital.bikinibottom.dvhub.ui.market.slotStarts
import capital.bikinibottom.dvhub.ui.market.tariffNote
import capital.bikinibottom.dvhub.ui.market.toggled
import capital.bikinibottom.dvhub.ui.news.filteredNews
import capital.bikinibottom.dvhub.ui.news.newsAge
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class MarketTextTest {
    // 12:20 deutscher Zeit
    private val now = Instant.parse("2026-12-22T11:20:00Z")
    private val hour = Instant.parse("2026-12-22T11:00:00Z")
    private val quarter = hour.plusSeconds(900)
    private val slot = EnergySlot(
        quarter, quarter.plusSeconds(900), solarToHomeKwh = 0.25, solarToBatteryKwh = 0.5, solarToGridKwh = 0.0,
        batteryToHomeKwh = 0.0, batteryToGridKwh = 0.0, gridToHomeKwh = 0.0, gridToBatteryKwh = 0.0,
    )
    private val prices = listOf(TariffPoint(hour, hour.plusSeconds(3600), 8.0, 31.2))

    @Test
    fun hourlyPriceAndQuarterHourEnergyAreNamedSeparately() {
        val r = PriceEnergyReading(prices, listOf(slot), now, now)
        assertEquals("Preis 12:00–13:00 · Energie 12:15–12:30 · läuft noch", r.title)
        assertEquals(listOf("Solar", "Haus", "Akku lädt", "Netzbezug", "Einspeisung"), r.values.map { it.name })
        assertEquals("3,0 kW · 0,75 kWh", r.values.first().text)
        assertTrue(r.spoken(true).contains("Bezug 31,2"))
        val later = PriceEnergyReading(prices, listOf(slot), hour.plusSeconds(1800), now)
        assertEquals("12:00–13:00", later.title)
        assertEquals("ohne Messwert nie 0", listOf("–", "–", "–", "–", "–"), later.values.map { it.text })
        assertEquals("Für diese Zeit gibt es keine Werte.", PriceEnergyReading(prices, emptyList(), hour.minusSeconds(1), now).title)
    }

    private fun readingOf(s: EnergySlot) = PriceEnergyReading(prices, listOf(s), s.start, now)
    private fun texts(s: EnergySlot) = readingOf(s).values.associate { it.name to it.text }

    @Test
    fun gridImportAndExportAreTwoValuesThatAreNeverNettedOut() {
        val both = texts(slot.copy(gridToHomeKwh = 0.9, solarToGridKwh = 0.3))
        assertEquals("3,6 kW · 0,90 kWh", both["Netzbezug"])
        assertEquals("1,2 kW · 0,30 kWh", both["Einspeisung"])
        for (s in listOf(slot.copy(gridToHomeKwh = 0.9), slot.copy(solarToGridKwh = 0.3), slot, EnergySlot(slot.start, slot.end))) {
            assertEquals(listOf("Netzbezug", "Einspeisung"), readingOf(s).values.takeLast(2).map { it.name })
        }
        assertEquals("ohne Fluss 0", "0,0 kW · 0,00 kWh", texts(slot.copy(gridToHomeKwh = 0.9))["Einspeisung"])
        assertEquals("ohne Fluss 0", "0,0 kW · 0,00 kWh", texts(slot.copy(solarToGridKwh = 0.3))["Netzbezug"])
        val missing = texts(EnergySlot(slot.start, slot.end))
        assertEquals("–", missing["Netzbezug"])
        assertEquals("–", missing["Einspeisung"])
        val spoken = readingOf(slot.copy(gridToHomeKwh = 0.9)).spoken(true)
        assertTrue(spoken, spoken.contains("Netzbezug 3,6 kW · 0,90 kWh, Einspeisung 0,0 kW · 0,00 kWh"))
    }

    @Test
    fun tappingTheSameSlotAgainClearsTheSelection() {
        val starts = slotStarts(prices, listOf(slot))
        assertEquals(listOf(hour, quarter), starts)
        val at = quarter.plusSeconds(60)
        assertEquals(at, toggled(null, at, starts))
        assertNull(toggled(at, quarter.plusSeconds(600), starts))
        assertEquals(hour, toggled(at, hour, starts))
    }

    private val today = MarketDay(MarketTime.key(now), MarketTime.startOfDay(now))
    private fun state(online: Boolean, extras: PlantExtras = PlantExtras()) = PlantUiState(
        LinkCredentials("pub", "box", "Anlage", "dev", "Handy", listOf("read"), jsonOf("v" to 1), "key", "wss://relay.invalid", emptyList(), "ref"),
        connection = if (online) Connection.Online(LinkRoute.Kind.LAN) else Connection.Idle, extras = extras,
    )

    @Test
    fun energyExistsOnlyForTodayAndSaysWhyItIsMissing() {
        assertEquals(listOf(slot), energyOf(today, listOf(slot), now))
        val tomorrow = MarketDay("2026-12-23", MarketTime.dayEnd(now))
        assertEquals(emptyList<EnergySlot>(), energyOf(tomorrow, listOf(slot), now))
        assertTrue(energyNote(state(true), tomorrow, emptyList(), now)!!.startsWith("Energiemengen werden gemessen"))
        assertTrue(energyNote(state(false), today, emptyList(), now)!!.endsWith("nicht verbunden."))
        assertNull("lädt noch", energyNote(state(true), today, emptyList(), now))
        assertEquals("gesperrt", energyNote(state(true, PlantExtras(energyError = "gesperrt")), today, emptyList(), now))
        assertNull(tariffNote(state(false), prices))
        assertTrue(tariffNote(state(false), prices.map { it.copy(importCt = null) })!!.startsWith("Der Bezugstarif kommt"))
    }

    @Test
    fun daysAreNamedInGermanTimeWithClassAndPosition() {
        val lateEvening = Instant.parse("2026-12-22T23:30:00Z")
        assertEquals("in Deutschland schon morgen", "Heute", MarketText.weekday(MarketTime.dayEnd(now), lateEvening))
        assertEquals("Do", MarketText.weekday(Instant.parse("2026-12-24T11:00:00Z"), now))
        assertEquals("22.12.", MarketText.dayMonth(now))
        val fixed = today.copy(priceClass = PriceClass.NORMAL, position = 0.08, slots = listOf(PricePoint(hour, quarter, 9.0)))
        assertEquals("Börse · normal", MarketText.classLine(fixed))
        assertEquals("nahe günstig · 8 %", MarketText.zoneDetail(fixed)!!.replace('\u00a0', ' '))
        assertEquals("über dem Üblichen", MarketText.zoneDetail(fixed.copy(position = 1.2), short = true))
        assertNull(MarketText.zoneDetail(today))
    }

    @Test
    fun importForecastSaysWhatItIsAndHowOld() {
        val o = ImportOutlook(ImportOutlook.Status.CACHED, hour, null, null, emptyList())
        assertEquals(
            "Prognose, Stand heute 12:00\nGespeicherte Prognose, eine neue ist gerade nicht abrufbar.", importNote(o, true, null, now),
        )
        assertEquals("Bezugspreis-Prognose nicht verfügbar.", importNote(o, false, null, now))
        assertTrue(importNote(o.copy(unavailableSince = hour), false, null, now).endsWith("seit heute 12:00."))
    }

    @Test
    fun newsAgeAndSourceFilter() {
        fun age(seconds: Long) = newsAge(now.minusSeconds(seconds), now, MarketTime.zone)
        assertEquals("vor 1 Min.", age(-30))
        assertEquals("vor 59 Min.", age(59 * 60 + 59))
        assertEquals("vor 23 Std.", age(24 * 3600 - 1))
        assertEquals("gestern", age(24 * 3600))
        assertEquals("vorgestern ist nicht gestern", "20. Dez.", age(47 * 3600))
        assertNull(newsAge(null, now, MarketTime.zone))
        fun item(n: Int, source: String) = NewsItem("t", "", "https://example.org/$n", source, now, null)
        val news = NewsState(items = listOf(item(1, "A"), item(2, "B")))
        assertEquals(listOf(2), filteredNews(news, "B").map { it.link.last().digitToInt() })
        assertEquals("eine verschwundene Quelle blendet nichts aus", 2, filteredNews(news, "C").size)
    }
}
