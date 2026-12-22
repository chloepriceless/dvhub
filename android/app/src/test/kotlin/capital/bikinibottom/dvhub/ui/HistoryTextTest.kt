package capital.bikinibottom.dvhub.ui

import capital.bikinibottom.dvhub.plant.HistoryComparison.Scope
import capital.bikinibottom.dvhub.plant.HistoryPeriod.DAY
import capital.bikinibottom.dvhub.plant.HistoryPeriod.MONTH
import capital.bikinibottom.dvhub.plant.HistoryPeriod.WEEK
import capital.bikinibottom.dvhub.plant.HistoryPeriod.YEAR
import capital.bikinibottom.dvhub.ui.history.HistoryText
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.LocalDate

class HistoryTextTest {
    private val today = LocalDate.of(2026, 12, 22)

    @Test
    fun titles() {
        assertEquals("Heute", HistoryText.title(DAY, today, today))
        assertEquals("Dienstag, 22. Dezember", HistoryText.subtitle(DAY, today, today))
        assertEquals("Sonntag, 20. Dezember", HistoryText.title(DAY, today.minusDays(2), today))
        assertNull(HistoryText.subtitle(DAY, today.minusDays(2), today))
        assertEquals("KW 52 · 2026", HistoryText.title(WEEK, today, today))
        assertEquals("Jahr der Woche, nicht des Tages", "KW 53 · 2026", HistoryText.title(WEEK, LocalDate.of(2027, 1, 2), today))
        assertEquals("Dezember 2026", HistoryText.title(MONTH, today, today))
        assertEquals("2026", HistoryText.title(YEAR, today, today))
    }

    @Test
    fun theRunningPeriodIsTheLastOne() {
        assertTrue(HistoryText.isCurrent(WEEK, LocalDate.of(2026, 12, 21), today))
        assertFalse(HistoryText.isCurrent(WEEK, LocalDate.of(2026, 12, 20), today))
        assertTrue(HistoryText.isCurrent(MONTH, LocalDate.of(2026, 12, 1), today))
        assertFalse(HistoryText.isCurrent(YEAR, LocalDate.of(2025, 12, 31), today))
    }

    @Test
    fun comparisonNamesTheSection() {
        assertEquals("Vergleich mit dem Vormonat, beide 1. bis 21.", HistoryText.comparison(Scope.First(21), MONTH))
        assertEquals("Vergleich mit der Vorwoche, beide nur Montag", HistoryText.comparison(Scope.First(1), WEEK))
        assertEquals("Vergleich mit der Vorwoche, beide Montag bis Mittwoch", HistoryText.comparison(Scope.First(3), WEEK))
        assertEquals("Vergleich mit dem Vorjahr, beide Januar bis November", HistoryText.comparison(Scope.First(11), YEAR))
        assertEquals("Vergleich mit gestern, beide bis 10:15", HistoryText.comparison(Scope.UntilMinute(615), DAY))
        assertEquals("Vergleich mit gestern, beide bis 24:00", HistoryText.comparison(Scope.UntilMinute(1440), DAY))
        assertEquals("Vergleich mit dem Vorjahr", HistoryText.comparison(Scope.Whole, YEAR))
    }
}
