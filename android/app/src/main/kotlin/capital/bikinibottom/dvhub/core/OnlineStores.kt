// OnlineStores.kt: Stand von Markt und Nachrichten, unabhängig von der gewählten Anlage. Wie
// MarketStore und NewsStore in OnlineService.swift. Alles läuft auf dem Hauptthread.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.MarketDay
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.NewsItem
import capital.bikinibottom.dvhub.plant.NewsPage
import capital.bikinibottom.dvhub.plant.OnlinePrices
import capital.bikinibottom.dvhub.plant.PricePoint
import capital.bikinibottom.dvhub.plant.ResidualOutlook
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.serialization.json.JsonElement
import java.io.IOException
import java.time.Instant

data class MarketState(
    /** `id` der Quelle; null: noch keine gewählt. */
    val source: String? = null,
    /** Preise und Prognose sind Beispielwerte der Demo, keine Börsendaten. */
    val isSample: Boolean = false,
    val prices: List<PricePoint> = emptyList(),
    val pricesAt: Instant? = null,
    val outlook: ResidualOutlook? = null,
    val outlookAt: Instant? = null,
    val loading: Boolean = false,
    val priceError: String? = null,
    val outlookError: String? = null,
) {
    fun pricesOn(day: Instant): List<PricePoint> = OnlinePrices.day(prices, day)

    /** Heute und morgen, für den Ersatz des Strompreises im Überblick. */
    fun upcoming(now: Instant): List<PricePoint> = pricesOn(now) + pricesOn(MarketTime.dayEnd(now))

    /** Heute, morgen (sobald fest) und die Prognosetage. */
    fun days(now: Instant): List<MarketDay> =
        MarketDay.build(MarketTime.startOfDay(now), MarketTime.dayEnd(now), ::pricesOn, outlook)
}

/**
 * Holt etwas von der Quelle. Eine Antwort der alten Quelle kommt nie in die Ansicht der neuen:
 * Nach einem Wechsel gilt `isCurrent` für laufende Abrufe nicht mehr.
 */
abstract class OnlineStore(protected val cache: OnlineCache, protected val now: () -> Instant) {
    protected var source: OnlineSource? = null
        private set

    /** Liefert false, wenn es dieselbe Quelle ist. */
    protected fun change(next: OnlineSource?): Boolean {
        if (next?.id == source?.id) return false
        source = next
        return true
    }

    /** Antwort oder Fehlertext. null: Inzwischen gilt eine andere Quelle. */
    protected suspend fun fetch(from: OnlineSource, path: String, query: Map<String, String>): Result? {
        val result = try {
            Result(from.get(path, query), null)
        } catch (e: OnlineException) {
            Result(null, onlineMessage(e))
        } catch (e: IOException) {
            Result(null, onlineMessage(e))
        }
        return result.takeIf { source === from }
    }

    protected class Result(val value: JsonElement?, val error: String?)

    protected fun restored(name: String): Pair<JsonElement, Instant>? = if (source?.caches == true) cache.load(name) else null

    protected fun keep(name: String, value: JsonElement) {
        if (source?.caches == true) cache.save(name, value)
    }
}

class MarketStore(cache: OnlineCache, now: () -> Instant = Instant::now) : OnlineStore(cache, now) {
    private val mutable = MutableStateFlow(MarketState())
    val state: StateFlow<MarketState> = mutable.asStateFlow()

    /** Quelle wechseln (Demo gewählt oder verlassen): Alles Bisherige verfällt. */
    fun use(next: OnlineSource?) {
        if (!change(next)) return
        val prices = restored("prices")
        val outlook = restored("outlook")
        mutable.value = MarketState(
            source = next?.id, isSample = next?.isSample == true,
            prices = OnlinePrices.parse(prices?.first), pricesAt = prices?.second,
            outlook = ResidualOutlook.from(outlook?.first), outlookAt = outlook?.second,
        )
    }

    /** Holt Preise, die älter als zehn, und eine Prognose, die älter als 30 Minuten ist. */
    suspend fun refresh(force: Boolean = false) {
        val from = source ?: return
        val s = mutable.value
        if (s.loading) return
        val at = now()
        val stalePrices = force || s.pricesAt == null || s.pricesAt.plusSeconds(600) < at || s.pricesOn(at).isEmpty()
        val staleOutlook = force || s.outlookAt == null || s.outlookAt.plusSeconds(1800) < at
        if (!stalePrices && !staleOutlook) return
        mutable.update { it.copy(loading = true) }
        try {
            if (stalePrices) loadPrices(from, at)
            if (staleOutlook && source === from) loadOutlook(from)
        } finally {
            if (source === from) mutable.update { it.copy(loading = false) }
        }
    }

    /** Gestern bis übermorgen 00:00 deutscher Zeit; morgen kommt, sobald die Auktion durch ist. */
    private suspend fun loadPrices(from: OnlineSource, at: Instant) {
        val today = MarketTime.startOfDay(at)
        val query = mapOf(
            "start" to MarketTime.startOfDay(today.minusSeconds(1)).toString(),
            "end" to MarketTime.dayEnd(MarketTime.dayEnd(today)).toString(),
        )
        val r = fetch(from, "api/prices", query) ?: return
        val prices = OnlinePrices.parse(r.value)
        if (r.value == null || prices.isEmpty()) {
            mutable.update { it.copy(priceError = r.error ?: tr("dvhub.online liefert gerade keine Preise.")) }
            return
        }
        mutable.update { it.copy(prices = prices, pricesAt = now(), priceError = null) }
        keep("prices", r.value)
    }

    private suspend fun loadOutlook(from: OnlineSource) {
        val r = fetch(from, "v1/residual-load/outlook", emptyMap()) ?: return
        val outlook = ResidualOutlook.from(r.value)
        if (r.value == null || outlook == null) {
            mutable.update { it.copy(outlookError = r.error ?: onlineMessage(OnlineException.BadAnswer())) }
            return
        }
        mutable.update { it.copy(outlook = outlook, outlookAt = now(), outlookError = null) }
        keep("outlook", r.value)
    }
}

data class NewsState(
    val source: String? = null,
    /** Die Meldungen sind Beispiele der Demo. */
    val isSample: Boolean = false,
    val items: List<NewsItem> = emptyList(),
    val total: Int = 0,
    val loading: Boolean = false,
    val error: String? = null,
    val loadedAt: Instant? = null,
    /** Neueste schon gesehene Meldung. */
    val lastSeen: Instant? = null,
) {
    val hasMore: Boolean get() = items.size < total
    val unseenCount: Int get() = items.count(::isUnseen)
    fun isUnseen(item: NewsItem): Boolean = lastSeen != null && item.publishedAt != null && item.publishedAt!! > lastSeen
}

/** Je Quelle ein eigenes Lesezeichen: Beispielmeldungen zählen nicht als gelesene echte. */
interface NewsBookmarks {
    fun load(source: String): Instant?
    fun save(source: String, at: Instant)
}

class NewsStore(cache: OnlineCache, private val bookmarks: NewsBookmarks, now: () -> Instant = Instant::now) : OnlineStore(cache, now) {
    private val mutable = MutableStateFlow(NewsState())
    val state: StateFlow<NewsState> = mutable.asStateFlow()

    fun use(next: OnlineSource?) {
        if (!change(next)) return
        val stored = restored("news")
        val page = NewsPage.from(stored?.first)
        mutable.value = NewsState(
            source = next?.id, isSample = next?.isSample == true,
            items = page?.items.orEmpty(), total = page?.total ?: 0, loadedAt = stored?.second?.takeIf { page != null },
            lastSeen = next?.let { bookmarks.load(it.id) },
        )
    }

    /** Alles bis zur neuesten Meldung gilt als gesehen (beim Verlassen der Nachrichten). */
    fun markSeen() {
        val id = source?.id ?: return
        val newest = mutable.value.items.mapNotNull { it.publishedAt }.maxOrNull() ?: return
        if (newest == mutable.value.lastSeen) return
        mutable.update { it.copy(lastSeen = newest) }
        bookmarks.save(id, newest)
    }

    suspend fun refresh(force: Boolean = false) {
        val s = mutable.value
        val fresh = s.loadedAt != null && s.loadedAt.plusSeconds(900) > now()
        if (force || !fresh || s.items.isEmpty()) load(0)
    }

    suspend fun loadMore() {
        if (mutable.value.hasMore) load(mutable.value.items.size)
    }

    private suspend fun load(offset: Int) {
        val from = source ?: return
        if (mutable.value.loading) return
        mutable.update { it.copy(loading = true) }
        try {
            val r = fetch(from, "api/news", mapOf("limit" to PAGE_SIZE.toString(), "offset" to offset.toString())) ?: return
            val page = NewsPage.from(r.value)?.takeIf { it.available }
            if (r.value == null || page == null) {
                mutable.update { it.copy(error = r.error ?: tr("Die Nachrichten sind gerade nicht verfügbar.")) }
                return
            }
            if (offset == 0) {
                mutable.update { it.copy(items = page.items, total = page.total, loadedAt = now(), error = null) }
                keep("news", r.value)
                if (mutable.value.lastSeen == null) markSeen()
            } else {
                mutable.update { s ->
                    val known = s.items.mapTo(HashSet()) { it.id }
                    val fresh = page.items.filter { it.id !in known }
                    // Kommt nichts Neues, nicht endlos weiterblättern.
                    s.copy(items = s.items + fresh, total = if (fresh.isEmpty()) s.items.size else page.total, error = null)
                }
            }
        } finally {
            if (source === from) mutable.update { it.copy(loading = false) }
        }
    }

    private companion object {
        const val PAGE_SIZE = 30
    }
}
