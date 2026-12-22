package capital.bikinibottom.dvhub.ui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TrailTest {
    @Test
    fun backLeadsToWhereYouCameFrom() {
        val fromOverview = Trail().open(Area.CONTROL)
        assertEquals("Not-Halt vom Überblick aus", Area.DASHBOARD, fromOverview.back().current)
        val fromMore = Trail().open(Area.PLAN).open(Area.MORE).open(Area.CONTROL)
        assertEquals(Area.MORE, fromMore.back().current)
        assertEquals("Mehr von der Seite Plan aus", Area.PLAN, fromMore.back().back().current)
        assertEquals(Area.PLAN, fromMore.highlighted(Area.tabs))
    }

    @Test
    fun tabsStartFresh() {
        val history = Trail().open(Area.MONEY).open(Area.HISTORY)
        assertEquals(listOf(Area.DASHBOARD, Area.HISTORY), history.areas)
        assertEquals(Trail(), history.open(Area.DASHBOARD))
        assertFalse(Trail().canGoBack)
        assertEquals(Trail(), Trail().back())
        assertEquals(listOf(Area.DASHBOARD, Area.SYSTEMS), history.open(Area.MORE).jump(Area.SYSTEMS).areas)
        assertEquals(Trail(), history.jump(Area.DASHBOARD))
    }

    @Test
    fun controlOnlyWithTheRight() {
        assertTrue(Area.CONTROL in Area.more(canControl = true))
        assertFalse(Area.CONTROL in Area.more(canControl = false))
        assertEquals(
            "Reihenfolge wie auf dem iPhone",
            listOf(Area.CONTROL, Area.INTEGRATIONS, Area.SYSTEM, Area.SYSTEMS, Area.APPEARANCE, Area.ABOUT), Area.more(canControl = true),
        )
        assertEquals(listOf(Area.DASHBOARD, Area.PLAN, Area.HISTORY, Area.MARKET, Area.NEWS), Area.tabs)
    }
}
