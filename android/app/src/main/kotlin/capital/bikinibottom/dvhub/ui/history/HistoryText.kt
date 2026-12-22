// HistoryText.kt: Zeitraum und Vergleich der Historie in Worten.

package capital.bikinibottom.dvhub.ui.history

import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.HistoryComparison.Scope
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.shared.Format
import java.time.DayOfWeek
import java.time.LocalDate
import java.time.LocalTime
import java.time.Month
import java.time.format.DateTimeFormatter
import java.time.format.TextStyle
import java.time.temporal.IsoFields

object HistoryText {
    private fun LocalDate.text(pattern: String): String = DateTimeFormatter.ofPattern(pattern, Format.locale).format(this)

    /** Erster Tag des Zeitraums; Wochen beginnen am Montag. */
    fun first(period: HistoryPeriod, date: LocalDate): LocalDate = when (period) {
        HistoryPeriod.DAY -> date
        HistoryPeriod.WEEK -> date.minusDays(date.dayOfWeek.value - 1L)
        HistoryPeriod.MONTH -> date.withDayOfMonth(1)
        HistoryPeriod.YEAR -> date.withDayOfYear(1)
    }

    fun shift(period: HistoryPeriod, date: LocalDate, count: Long): LocalDate = when (period) {
        HistoryPeriod.DAY -> date.plusDays(count)
        HistoryPeriod.WEEK -> date.plusWeeks(count)
        HistoryPeriod.MONTH -> date.plusMonths(count)
        HistoryPeriod.YEAR -> date.plusYears(count)
    }

    /** Der laufende Zeitraum: Weiter geht es nicht. */
    fun isCurrent(period: HistoryPeriod, date: LocalDate, today: LocalDate): Boolean =
        first(period, date) >= first(period, today)

    fun title(period: HistoryPeriod, date: LocalDate, today: LocalDate): String = when (period) {
        HistoryPeriod.DAY -> when (date) {
            today, today.minusDays(1) -> Format.day(date, today)
            else -> date.text("EEEE, d. MMMM")
        }
        HistoryPeriod.WEEK -> tr(
            "KW %@ · %@", date.get(IsoFields.WEEK_OF_WEEK_BASED_YEAR), date.get(IsoFields.WEEK_BASED_YEAR),
        )
        HistoryPeriod.MONTH -> date.text("MMMM yyyy")
        HistoryPeriod.YEAR -> date.text("yyyy")
    }

    fun subtitle(period: HistoryPeriod, date: LocalDate, today: LocalDate): String? = when (period) {
        HistoryPeriod.DAY -> if (date == today || date == today.minusDays(1)) date.text("EEEE, d. MMMM") else null
        HistoryPeriod.WEEK -> first(period, date).let { "${it.text("d. MMM")} – ${it.plusDays(6).text("d. MMM")}" }
        else -> null
    }

    /** Womit verglichen wird, einmal für alle Karten. */
    fun comparison(scope: Scope, period: HistoryPeriod): String = when (scope) {
        Scope.Whole -> when (period) {
            HistoryPeriod.DAY -> tr("Vergleich mit dem Vortag")
            HistoryPeriod.WEEK -> tr("Vergleich mit der Vorwoche")
            HistoryPeriod.MONTH -> tr("Vergleich mit dem Vormonat")
            HistoryPeriod.YEAR -> tr("Vergleich mit dem Vorjahr")
        }
        is Scope.UntilMinute -> {
            val time = if (scope.minute >= 24 * 60) "24:00" else LocalTime.of(scope.minute / 60, scope.minute % 60).toString()
            tr("Vergleich mit gestern, beide bis %@", time)
        }
        is Scope.First -> when (period) {
            HistoryPeriod.WEEK ->
                if (scope.count == 1) tr("Vergleich mit der Vorwoche, beide nur Montag")
                else tr(
                    "Vergleich mit der Vorwoche, beide Montag bis %@",
                    DayOfWeek.of(scope.count.coerceIn(1, 7)).getDisplayName(TextStyle.FULL, Format.locale),
                )
            HistoryPeriod.YEAR ->
                if (scope.count == 1) tr("Vergleich mit dem Vorjahr, beide nur Januar")
                else tr(
                    "Vergleich mit dem Vorjahr, beide Januar bis %@",
                    Month.of(scope.count.coerceIn(1, 12)).getDisplayName(TextStyle.FULL_STANDALONE, Format.locale),
                )
            else -> tr("Vergleich mit dem Vormonat, beide 1. bis %@.", scope.count)
        }
    }

    /** Zeile der Tabelle und Ablesen im Diagramm. */
    fun row(period: HistoryPeriod, date: LocalDate): String =
        date.text(if (period == HistoryPeriod.YEAR) "LLLL" else "EE, d. MM.")

    /** Kurz unter einem Balken: J, F, M … oder Mo, Di … oder der Tag. */
    fun axis(period: HistoryPeriod, date: LocalDate): String = when (period) {
        HistoryPeriod.YEAR -> date.text("LLLLL")
        HistoryPeriod.WEEK -> date.dayOfWeek.getDisplayName(TextStyle.SHORT, Format.locale)
        else -> date.dayOfMonth.toString()
    }
}
