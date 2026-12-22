// NewsScreen.kt: Energie-Meldungen von dvhub.online als Liste mit Bildern und Quellenfilter. Eine
// Meldung öffnet als Seite, der ganze Artikel im Browser. Wie NewsView.swift.

package capital.bikinibottom.dvhub.ui.news

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.GridItemSpan
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.NewsState
import capital.bikinibottom.dvhub.core.NewsStore
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.NewsItem
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AuroraBackground
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Dot
import capital.bikinibottom.dvhub.ui.design.EmptyState
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Layout
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.rememberNow
import kotlinx.coroutines.launch
import java.time.ZoneId
import java.time.format.DateTimeFormatter

@Composable
fun NewsScreen(store: NewsStore, news: NewsState, padding: PaddingValues, open: (NewsItem) -> Unit) {
    val scope = rememberCoroutineScope()
    var source by rememberSaveable(news.source) { mutableStateOf<String?>(null) }
    LaunchedEffect(news.source) { store.refresh() }
    val sources = newsSources(news)
    val items = filteredNews(news, source)
    Box(Modifier.fillMaxSize()) {
        AuroraBackground()
        BoxWithConstraints(Modifier.fillMaxSize().padding(padding)) {
            val columns = if (maxWidth - 32.dp >= Layout.twoColumns && !isLargeText()) 2 else 1
            val side = ((maxWidth - 1100.dp) / 2).coerceAtLeast(16.dp)
            val full: (Any?) -> GridItemSpan = { GridItemSpan(columns) }
            // Nur sichtbare Meldungen laden ihr Bild.
            LazyVerticalGrid(
                GridCells.Fixed(columns), Modifier.fillMaxSize().testTag("newsList"),
                contentPadding = PaddingValues(side, 12.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp), horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                if (news.error != null) item("error", { full(null) }) {
                    NoticeBanner(if (items.isEmpty()) news.error else tr("%@ Gezeigt wird der letzte Stand.", news.error), icon = Symbols.NoLink)
                }
                if (sources.size > 1) item("sources", { full(null) }) {
                    Row(Modifier.horizontalScroll(rememberScrollState()), Arrangement.spacedBy(6.dp)) {
                        for (s in listOf(null) + sources) FilterChip(
                            s == source || (s == null && source !in sources), { source = s }, { Text(s ?: tr("Alle")) },
                            Modifier.testTag("newsSource.${s ?: "all"}"),
                        )
                    }
                }
                if (items.isEmpty()) item("empty", { full(null) }) {
                    if (news.loading) Box(Modifier.fillMaxWidth().height(240.dp), Alignment.Center) { CircularProgressIndicator() }
                    else GlassCard { EmptyState(tr("Keine Nachrichten"), Symbols.News, text = tr("Oben auf „Aktualisieren“ tippen.")) }
                    return@item
                }
                items.firstOrNull()?.let { first ->
                    item(first.id, { full(null) }) { Hero(first, news.isUnseen(first)) { open(first) } }
                }
                items(items.drop(1), { it.id }) { item ->
                    NewsRow(item, news.isUnseen(item)) { open(item) }
                    if (source == null && item.id == items.last().id) LaunchedEffect(item.id) { store.loadMore() }
                }
                if (items.isNotEmpty()) item("end", { full(null) }) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        if (news.loading) CircularProgressIndicator(Modifier.padding(12.dp))
                        else if (news.hasMore) TextButton({ scope.launch { store.loadMore() } }) { Text(tr("Ältere Meldungen laden")) }
                        Text(
                            if (news.isSample) tr("Beispielmeldungen der Demo – keine echten Nachrichten. Ohne Demo stehen hier die Energie-Meldungen von dvhub.online.")
                            else tr("Quelle: DVhub-Nachrichten (dvhub.online). Die Artikel gehören den genannten Redaktionen."),
                            Modifier.fillMaxWidth(), Brand.colors.dim, style = MaterialTheme.typography.labelSmall,
                        )
                    }
                }
            }
        }
    }
}

/** Zeichen statt eines Bildes: So bebildert die Demo ihre Beispielmeldungen (Namen von iOS). */
private fun sampleSymbol(name: String): ImageVector = when {
    name.startsWith("sun") -> Symbols.Solar
    name.startsWith("battery") -> Symbols.Battery
    name.startsWith("exclamationmark") -> Symbols.Stop
    name.startsWith("bolt.car") -> Symbols.Car
    name == "wind" -> Symbols.Wind
    name.startsWith("square") -> Symbols.Plants
    name.startsWith("chart") -> Symbols.Market
    name.startsWith("arrow") -> Symbols.Swap
    else -> Symbols.News
}

@Composable
private fun Picture(item: NewsItem, modifier: Modifier) {
    val c = Brand.colors
    Box(
        modifier.background(Brush.linearGradient(listOf(c.bg2, c.blue.copy(alpha = 0.35f), c.violet.copy(alpha = 0.3f)))),
        Alignment.Center,
    ) {
        val symbol = item.symbolName
        val picture = item.imageUrl?.let { rememberWebImage(it) }
        when {
            symbol != null -> Icon(sampleSymbol(symbol), null, Modifier.fillMaxSize(0.45f), c.cyan)
            picture != null -> Image(picture, null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
            else -> Text(item.source.take(1), color = c.text.copy(alpha = 0.3f), style = MaterialTheme.typography.displaySmall, fontWeight = FontWeight.Bold)
        }
    }
}

@Composable
private fun Meta(item: NewsItem, unseen: Boolean) {
    val c = Brand.colors
    val now by rememberNow()
    val style = MaterialTheme.typography.labelSmall.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold)
    // Bei großer Schrift rückt das Alter in die nächste Zeile, statt die Quelle zu kürzen.
    FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), itemVerticalAlignment = Alignment.CenterVertically) {
        if (unseen) {
            Dot(c.cyan)
            Text(tr("neu"), color = c.cyan, style = style)
        }
        Text(item.source.uppercase(Format.locale), color = c.cyan, style = style)
        newsAge(item.publishedAt, now, ZoneId.systemDefault())?.let { Text("· $it", color = c.dim, style = style, maxLines = 1) }
    }
}

@Composable
private fun NewsCard(open: () -> Unit, modifier: Modifier = Modifier, content: @Composable () -> Unit) {
    val c = Brand.colors
    Card(
        open, modifier.fillMaxWidth().semantics(mergeDescendants = true) {}, shape = RoundedCornerShape(20.dp),
        colors = CardDefaults.cardColors(containerColor = c.card, contentColor = c.text), border = BorderStroke(1.dp, c.border),
    ) { content() }
}

@Composable
private fun Hero(item: NewsItem, unseen: Boolean, open: () -> Unit) {
    val c = Brand.colors
    NewsCard(open, Modifier.testTag("newsHero")) {
        Picture(item, Modifier.fillMaxWidth().height(180.dp))
        Column(Modifier.padding(14.dp), Arrangement.spacedBy(6.dp)) {
            Meta(item, unseen)
            Text(item.title, style = MaterialTheme.typography.titleLarge, fontWeight = FontWeight.Bold)
            if (item.excerpt.isNotEmpty()) {
                Text(item.excerpt, color = c.text2, style = MaterialTheme.typography.bodyMedium, maxLines = 3, overflow = TextOverflow.Ellipsis)
            }
        }
    }
}

@Composable
private fun NewsRow(item: NewsItem, unseen: Boolean, open: () -> Unit) {
    val c = Brand.colors
    NewsCard(open, Modifier.testTag("newsRow")) {
        Row(Modifier.padding(12.dp), Arrangement.spacedBy(12.dp)) {
            Column(Modifier.weight(1f), Arrangement.spacedBy(5.dp)) {
                Meta(item, unseen)
                Text(item.title, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.SemiBold, maxLines = 4, overflow = TextOverflow.Ellipsis)
                if (item.excerpt.isNotEmpty()) {
                    Text(item.excerpt, color = c.text2, style = MaterialTheme.typography.bodySmall, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
            }
            Picture(item, Modifier.size(84.dp).clip(RoundedCornerShape(14.dp)))
        }
    }
}

// ── Eine Meldung ────────────────────────────────────────────────────────────

@Composable
fun ArticleScreen(item: NewsItem, isSample: Boolean, padding: PaddingValues) {
    val c = Brand.colors
    val context = LocalContext.current
    var failed by remember { mutableStateOf(false) }
    AuroraPage(padding) {
        // Auf breiten Geräten bleibt die Spalte schmal genug zum Lesen.
        Column(
            Modifier.widthIn(max = 620.dp).fillMaxWidth().align(Alignment.CenterHorizontally).testTag("articleContent"),
            Arrangement.spacedBy(14.dp),
        ) {
            Picture(item, Modifier.fillMaxWidth().height(220.dp).clip(RoundedCornerShape(18.dp)))
            Meta(item, false)
            Text(item.title, color = c.text, style = MaterialTheme.typography.headlineSmall, fontWeight = FontWeight.Bold)
            item.publishedAt?.let {
                val date = DateTimeFormatter.ofPattern("EEEE, d. MMMM yyyy, HH:mm", Format.locale).format(it.atZone(ZoneId.systemDefault()))
                Text(date, color = c.text2, style = MaterialTheme.typography.bodySmall)
            }
            if (item.excerpt.isNotEmpty()) Text(item.excerpt, color = c.text2, style = MaterialTheme.typography.bodyLarge)
            if (isSample) {
                NoticeBanner(
                    tr("Beispielmeldung der Demo. Die echten Meldungen stehen auf dvhub.online – und hier, sobald die Demo beendet ist."),
                    tint = c.violet,
                )
            }
            val url = item.linkUrl ?: return@Column
            Button({ failed = !openInBrowser(context, url) }, Modifier.fillMaxWidth().heightIn(min = 52.dp).testTag("readArticle")) {
                Text(if (isSample) tr("Nachrichten auf dvhub.online") else tr("Ganzen Artikel lesen"))
            }
            Text(Uri.parse(url).host.orEmpty(), Modifier.align(Alignment.CenterHorizontally), c.dim, style = MaterialTheme.typography.labelMedium)
            if (failed) NoticeBanner(tr("Auf diesem Gerät ist kein Browser eingerichtet."))
        }
    }
}

/** Zeigt die Website in der App (Custom Tab), wenn der Browser das kann, sonst im Browser selbst. */
private fun openInBrowser(context: Context, url: String): Boolean = start(
    context,
    Intent(Intent.ACTION_VIEW, Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE)
        .putExtras(Bundle().apply { putBinder("android.support.customtabs.extra.SESSION", null) }),
)

fun shareLink(context: Context, item: NewsItem) {
    val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, item.linkUrl).putExtra(Intent.EXTRA_SUBJECT, item.title)
    start(context, Intent.createChooser(send, null))
}

private fun start(context: Context, intent: Intent): Boolean = try {
    context.startActivity(intent)
    true
} catch (_: ActivityNotFoundException) {
    false
}
