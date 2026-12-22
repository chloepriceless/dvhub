package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.more.IntegrationAnswers
import capital.bikinibottom.dvhub.ui.more.Tone
import capital.bikinibottom.dvhub.ui.more.controlRows
import capital.bikinibottom.dvhub.ui.more.eosVersion
import capital.bikinibottom.dvhub.ui.more.exchangeRows
import capital.bikinibottom.dvhub.ui.more.flowValue
import capital.bikinibottom.dvhub.ui.more.integrationCards
import capital.bikinibottom.dvhub.ui.more.lastWrites
import capital.bikinibottom.dvhub.ui.more.operationRows
import capital.bikinibottom.dvhub.ui.more.pricingRows
import capital.bikinibottom.dvhub.ui.more.setupRows
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant
import java.util.Locale

class IntegrationTextsTest {
    init { Locale.setDefault(Locale.GERMANY) }

    private val now = Instant.parse("2026-12-22T09:00:00Z")
    private fun answers(vararg a: Triple<String, Int, Any?>) =
        a.fold(IntegrationAnswers()) { all, (key, status, body) -> all.with(key, status, jsonOf("x" to body)["x"]!!) }
    private fun card(key: String, body: Any?, status: Int = 200) = integrationCards(answers(Triple(key, status, body)), now)

    @Test
    fun nothingAnsweredShowsNothing() {
        assertTrue(integrationCards(IntegrationAnswers(), now).isEmpty())
        assertTrue("503 ist kein Zustand", card("eos", emptyMap<String, Any>(), 503).isEmpty())
    }

    /** Nach einem Fehler steht nicht weiter der alte Zustand da. */
    @Test
    fun aFailedReadRemovesTheOldState() {
        val before = answers(Triple("eos", 200, mapOf("status" to "up")))
        assertEquals("läuft", integrationCards(before, now).single().state)
        assertTrue(integrationCards(before.with("eos", 500, jsonOf()), now).isEmpty())
    }

    @Test
    fun withoutProTheCardSaysSo() {
        for (key in listOf("eos", "vpn")) card(key, emptyMap<String, Any>(), 403).single().let {
            assertEquals("Pro", it.state)
            assertEquals(Tone.PRO, it.tone)
        }
    }

    @Test
    fun theVpnSpeaksPlainly() {
        fun state(status: String, on: Boolean = true) = card("vpn", mapOf("enabled" to on, "status" to status)).single().let { it.state to it.tone }
        assertEquals("verbunden" to Tone.GOOD, state("connected"))
        assertEquals("getrennt" to Tone.WARN, state("disconnected"))
        assertEquals("Störung" to Tone.BAD, state("error"))
        assertEquals("ein neues Wort erscheint nicht roh", "unbekannt" to Tone.WARN, state("rekeying"))
        assertEquals("aus" to Tone.OFF, state("connected", on = false))
        val expired = card("vpn", mapOf("enabled" to true, "status" to "connected", "certDaysRemaining" to -3)).single().rows.single()
        assertEquals("abgelaufen" to Tone.BAD, expired.value to expired.tone)
    }

    /** Fehlende Werte fehlen; eine gemessene 0 bleibt 0. */
    @Test
    fun missingValuesHaveNoRow() {
        val health = mapOf("victron" to mapOf("status" to "warn", "statusReason" to "errors", "latencyMs" to null, "errors24h" to 0))
        val c = card("health", health).single()
        assertEquals("instabil", c.state)
        assertEquals(listOf("Fehler in 24 h" to "0"), c.rows.map { it.label to it.value })
        val devices = card("devices", listOf(mapOf("name" to "Pumpe", "online" to true), mapOf("name" to "Stab", "online" to false, "powerW" to 5))).single()
        assertEquals("1 von 2 online", devices.state)
        assertEquals(listOf(Format.NONE, "offline"), devices.rows.map { it.value })
        assertTrue("ohne eingerichtete Grenze keine Karte", card("feedInCap", mapOf("configured" to false)).isEmpty())
    }

    @Test
    fun theEosVersionNamesOurBuild() {
        assertEquals("DVhub-EOS 5", eosVersion(jsonOf("version" to "0.4", "dvhubEos" to mapOf("label" to "DVhub-EOS 5"))))
        assertEquals("b7 · Rust-Kern 1.2", eosVersion(jsonOf("version" to "0.4", "dvhubEos" to mapOf("label" to " ", "build" to "b7", "nativeCore" to "1.2"))))
        assertEquals("0.4", eosVersion(jsonOf("version" to "0.4")))
        assertNull(eosVersion(jsonOf()))
    }

    @Test
    fun setupListsWhatIsConfigured() {
        val rows = setupRows(
            jsonOf(
                "mqtt" to mapOf("enabled" to true, "connected" to false, "embedded" to true, "topicCount" to 12, "passwordSet" to false),
                "dveos" to mapOf("enabled" to true, "active" to false),
                "evcc" to mapOf("configured" to true, "reachable" to true, "loadpointCount" to 1, "charger" to mapOf("reachable" to false)),
                "p14a" to mapOf("available" to true, "active" to true, "devices" to 2, "limitW" to 4200),
            ),
            now,
        ).associateBy { it.id }
        assertEquals("nicht verbunden", rows.getValue("mqtt").state)
        assertEquals("Broker auf der Anlage · 12 Themen · ohne Passwort", rows.getValue("mqtt").detail)
        assertEquals("an, plant nicht", rows.getValue("dveos").state)
        assertEquals("die Wallbox selbst zählt", "nicht erreichbar", rows.getValue("evcc").state)
        assertEquals("1 Ladepunkt", rows.getValue("evcc").detail)
        assertEquals("2 Geräte · Grenze ${Format.power(4200.0)}", rows.getValue("p14a").detail)
        assertFalse("tesla" in rows || "eebus" in rows || "loxone" in rows || "solcast" in rows)
        assertEquals("nicht eingerichtet", rows.getValue("victron").state)
    }

    @Test
    fun flowValuesKeepSignAndUnit() {
        assertEquals("−1,2 kW", flowValue(-1200.0, "W").replace('\u00a0', ' '))
        assertEquals("12 A", flowValue(12.0, "A"))
        assertEquals("–", flowValue(null, "W"))
        val writes = lastWrites(jsonOf("out" to mapOf("lastWrites" to List(9) { mapOf("key" to "neu", "value" to null) })), now)
        assertEquals(6, writes.size)
        assertEquals("Vorgabe" to "–", writes[0].label to writes[0].value)
    }

    @Test
    fun theSystemPageShowsOnlyWhatThePlantSays() {
        val none = jsonOf()
        assertTrue(operationRows(none, now).isEmpty())
        assertNull(pricingRows(none))
        assertNull(exchangeRows(none, now))
        assertNull(controlRows(none, null))
        assertEquals("nicht eingerichtet", pricingRows(jsonOf("userEnergyPricing" to mapOf("mode" to "fixed")))!!.single().value)
        val db = operationRows(jsonOf("telemetry" to mapOf("enabled" to true, "ok" to false)), now).single()
        assertEquals("Störung" to Tone.BAD, db.value to db.tone)
    }

    @Test
    fun pricesBelongToTheTariff() {
        val parts = mapOf("energyMarkupCtKwh" to 2, "vatPct" to 19)
        fun labels(mode: String) = pricingRows(
            jsonOf("userEnergyPricing" to mapOf("configured" to true, "mode" to mode, "fixedGrossImportCtKwh" to 30, "dynamicComponents" to parts)),
        )!!.map { it.label }
        assertEquals(listOf("Bezugstarif", "Festpreis brutto"), labels("fixed"))
        assertEquals(listOf("Bezugstarif", "Aufschlag des Anbieters", "Mehrwertsteuer"), labels("dynamic"))
        assertEquals(listOf("Bezugstarif"), labels("provider"))
    }

    /** €/MWh der Börse werden ct/kWh, auch negativ. */
    @Test
    fun exchangePricesAreCentPerKwh() {
        val rows = exchangeRows(jsonOf("epex" to mapOf("ok" to true, "summary" to mapOf("todayMin" to -15, "todayMax" to 204, "tomorrowMin" to 3))), now)!!
        assertEquals(listOf("Zustand", "Heute"), rows.map { it.label })
        assertEquals("−1,5 bis 20,4 ct", rows[1].value.replace('\u00a0', ' ').replace('-', '−'))
    }

    @Test
    fun theControlCardCountsRules() {
        val rows = controlRows(
            jsonOf(
                "schedule" to mapOf(
                    "rules" to listOf(mapOf("enabled" to false), mapOf("id" to "a")),
                    "smallMarketAutomation" to mapOf("lastRunDate" to "2026-12-21", "generatedRuleCount" to 1),
                ),
            ),
            10.0,
        )!!
        assertEquals(listOf("1 aktiv von 2", "21.12.2026", "10 %"), rows.map { it.value.replace('\u00a0', ' ') })
        assertEquals("1 Regel erzeugt", rows[1].hint)
    }
}
