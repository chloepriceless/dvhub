package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.ui.plan.AutomationForm
import capital.bikinibottom.dvhub.ui.plan.DefaultsForm
import capital.bikinibottom.dvhub.ui.plan.RuleForm
import capital.bikinibottom.dvhub.ui.plan.originName
import capital.bikinibottom.dvhub.ui.plan.parseNumber
import capital.bikinibottom.dvhub.ui.plan.plain
import capital.bikinibottom.dvhub.ui.plan.targetValue
import capital.bikinibottom.dvhub.ui.plan.typedNumber
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Locale

class ScheduleFormsTest {
    init { Locale.setDefault(Locale.GERMANY) }

    private fun rule(vararg f: Pair<String, Any?>) = ScheduleEdit.rules(
        jsonOf("rules" to listOf(jsonOf("id" to "m1", "target" to "gridSetpointW", "start" to "6:00", "end" to "8:00", *f))),
    ).single()

    @Test
    fun feedingInIsSentNegativeAndBuyingPositive() {
        val f = RuleForm(amount = "3000")
        assertEquals(-3000.0, f.draft!!.value, 0.0)
        assertEquals(3000.0, f.copy(feedIn = false).draft!!.value, 0.0)
        assertEquals(40.0, f.copy(target = ScheduleEdit.CHARGE_CURRENT, amount = "40").draft!!.value, 0.0)
        assertEquals("0 bleibt 0, nicht -0", "0.0", f.copy(amount = "0").draft!!.value.toString())
    }

    /** Öffnen und speichern ohne Änderung schickt dieselben Werte. */
    @Test
    fun openingARuleKeepsItsExactValues() {
        val f = RuleForm.of(rule("value" to -2750.5, "stopSocPct" to 22.5, "enabled" to false))
        assertEquals("2750,5", f.amount)
        assertEquals(ScheduleEdit.Draft("gridSetpointW", "06:00", "08:00", -2750.5, 22.5, false), f.draft)
        assertTrue(f.change() is ScheduleEdit.Change.Update)
        assertNotNull(f.removal())
        assertNull(RuleForm().removal())
    }

    @Test
    fun emptyOrBadInputCannotBeSaved() {
        assertNull(RuleForm().change())
        assertNotNull(RuleForm().problem)
        assertNotNull(RuleForm(amount = "3,,5").problem)
        assertNotNull(RuleForm(amount = "200000").problem)
        assertNotNull(RuleForm(amount = "10", start = "12:00", end = "12:00").problem)
        assertNull(RuleForm(amount = "3000").problem)
        assertEquals("5.000 sind fünftausend", 5000.0, parseNumber(typedNumber("5.000"))!!, 0.0)
        assertNull(parseNumber(""))
        assertEquals("4000", plain(4000.0))
    }

    /** Ein Stopp-Stand beim Beziehen bleibt sichtbar und abschaltbar, wird aber nicht neu angeboten. */
    @Test
    fun theStopLevelFollowsTheDirection() {
        val buy = RuleForm(amount = "2000", feedIn = false)
        assertFalse(buy.offersStop)
        assertTrue(buy.copy(stopOn = true).warnsStop)
        assertEquals(20.0, buy.copy(stopOn = true).draft!!.stopSocPct!!, 0.0)
        assertFalse(RuleForm(amount = "2000", stopOn = true).warnsStop)
        assertNull(RuleForm(target = ScheduleEdit.CHARGE_CURRENT, amount = "20", stopOn = true).draft!!.stopSocPct)
    }

    /** 60 A dürfen nicht unbemerkt zu 60 W werden. */
    @Test
    fun anotherKindStartsWithoutAnAmount() {
        val f = RuleForm.of(rule("value" to -60))
        assertEquals("", f.withTarget(ScheduleEdit.CHARGE_CURRENT).amount)
        assertEquals("60", f.withTarget(ScheduleEdit.GRID_SETPOINT).amount)
    }

    @Test
    fun defaultsSendOnlyWhatChanged() {
        val config = jsonOf("defaultGridSetpointW" to -40, "defaultChargeCurrentA" to 100, "defaultFeedExcessDcPv" to 1)
        val f = DefaultsForm.of(config)
        assertNull(f.body(config))
        assertEquals(jsonOf("defaultGridSetpointW" to 40.0), f.copy(feedIn = false).body(config))
        assertEquals(jsonOf("defaultFeedExcessDcPv" to 0), f.copy(dcFeed = false).body(config))
        assertNull("leer ist nicht 0", f.copy(charge = "").body(config))
        assertNull(f.copy(grid = "").body(config))
        val bare = jsonOf("defaultGridSetpointW" to 0)
        assertNull("was die Anlage nicht nennt, wird nicht erfunden", DefaultsForm.of(bare).body(bare))
    }

    @Test
    fun automationSendsOnlyWhatChangedAndKeepsTheSign() {
        val config = jsonOf(
            "enabled" to false, "searchWindowStart" to "14:00", "searchWindowEnd" to "09:00", "minSocPct" to 22.5, "maxDischargeW" to -8000,
        )
        val f = AutomationForm.of(config)
        assertNull(f.body(config))
        assertEquals(jsonOf("enabled" to true), f.copy(on = true).body(config))
        assertEquals(jsonOf("maxDischargeW" to -6000.0), f.copy(maxW = "6000").body(config))
        assertNull(f.copy(maxW = "").body(config))
        val fromPlant = jsonOf("enabled" to false, "maxDischargeW" to -8000, "maxDischargeFromPlant" to true)
        assertNull(AutomationForm.of(fromPlant).copy(maxW = "1").body(fromPlant))
    }

    @Test
    fun valuesAndOriginsReadLikeOnTheIPhone() {
        assertEquals("unbegrenzt", targetValue("maxDischargeW", -1.0))
        assertEquals("40 A", targetValue("chargeCurrentA", 40.0))
        assertEquals("–", targetValue("minSocPct", null))
        assertNull(originName(null))
        assertEquals("eine unbekannte Kennung erscheint nicht roh", "Steuerung", originName("neu_xyz"))
    }
}
