package capital.bikinibottom.dvhub.ui.news

import capital.bikinibottom.dvhub.core.NewsState
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.NewsItem
import capital.bikinibottom.dvhub.shared.Format
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter

/** „vor 5 Min.“, „vor 6 Std.“, „gestern“, sonst das Datum. */
fun newsAge(at: Instant?, now: Instant, zone: ZoneId): String? {
    if (at == null) return null
    // Eine Uhr, die nachgeht, macht aus einer neuen Meldung keine aus der Zukunft.
    val minutes = Duration.between(at, now).toMinutes().coerceAtLeast(1)
    val day = at.atZone(zone).toLocalDate()
    return when {
        minutes < 60 -> tr("vor %@ Min.", minutes)
        minutes < 24 * 60 -> tr("vor %@ Std.", minutes / 60)
        day == now.atZone(zone).toLocalDate().minusDays(1) -> tr("gestern")
        else -> DateTimeFormatter.ofPattern("d. MMM", Format.locale).format(day)
    }
}

/** Quellen in der Reihenfolge ihrer neuesten Meldung. */
fun newsSources(news: NewsState): List<String> = news.items.map { it.source }.filter { it.isNotEmpty() }.distinct()

/** Ein Filter auf eine Quelle, die es nicht (mehr) gibt, blendet nichts aus. */
fun filteredNews(news: NewsState, source: String?): List<NewsItem> =
    if (source == null || source !in newsSources(news)) news.items else news.items.filter { it.source == source }
