// News.kt: Nachrichten von dvhub.online (/api/news). Wie Market.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import java.time.Instant

data class NewsItem(
    val title: String,
    val excerpt: String,
    val link: String,
    val source: String,
    val publishedAt: Instant?,
    val image: String?,
) {
    val id: String get() = link

    /**
     * Artikel im Browser öffnen: http und https sind erlaubt, weil der Nutzer ihn selbst
     * antippt. `javascript:`, `data:` und Ähnliches nicht.
     */
    val linkUrl: String? get() = webUrl(link)

    /** Bilder nur über https: fremde Bilder nie unverschlüsselt in die App laden. */
    val imageUrl: String? get() = image?.let(::webUrl)?.takeIf { it.startsWith("https:", ignoreCase = true) }

    /**
     * Systemsymbol statt eines Bildes („symbol:<Name>“). So bebildert die Demo ihre
     * Beispielmeldungen, ohne etwas aus dem Netz zu laden. Die Namen sind die von iOS.
     */
    val symbolName: String?
        get() = image?.takeIf { it.startsWith(SYMBOL_PREFIX) }?.removePrefix(SYMBOL_PREFIX)?.takeIf(symbol::matches)

    companion object {
        const val SYMBOL_PREFIX = "symbol:"

        private val symbol = Regex("""[A-Za-z0-9.]{1,60}""")

        // Schema, Rechnername, dann beliebig weiter ohne Steuerzeichen. Ein Rückstrich im
        // Namensteil ist verboten: Browser lesen ihn als „/“.
        private val address = Regex(
            """https?://([^/?#@\\\s]*@)?(\[[0-9a-f:.]+\]|[^/?#@:\[\]\\\s]+)(:[0-9]*)?([/?#][^\u0000-\u001f\u007f]*)?""",
            RegexOption.IGNORE_CASE,
        )

        internal fun webUrl(text: String): String? = text.trim().takeIf(address::matches)
    }
}

data class NewsPage(
    val items: List<NewsItem>,
    val total: Int,
    val offset: Int,
    val available: Boolean,
) {
    companion object {
        fun from(v: JsonElement?): NewsPage? {
            val rows = v["items"].array ?: return null
            val items = rows.mapNotNull(::item).distinctBy { it.link }
            return NewsPage(
                items = items,
                total = v["total"].number?.toInt() ?: items.size,
                offset = v["offset"].number?.toInt() ?: 0,
                available = v["available"].bool ?: true,
            )
        }

        private fun item(row: JsonElement): NewsItem? {
            val title = row["title"].string?.let(::clean)?.takeIf { it.isNotEmpty() } ?: return null
            val link = row["link"].string?.takeIf { NewsItem.webUrl(it) != null } ?: return null
            return NewsItem(
                title = title,
                excerpt = clean(row["excerpt"].string.orEmpty()).takeIf { it != title }.orEmpty(),
                link = link,
                source = clean(row["source_name"].string.orEmpty()),
                publishedAt = parseIsoInstant(row["published_at"].string),
                image = row["image"].string,
            )
        }

        private val tag = Regex("<[^>]+>")

        // Auf der JVM trifft `\s` nur ASCII, auf Android auch das geschützte Leerzeichen.
        private val space = Regex("""[\s\p{Z}]+""")

        // `&amp;` zuletzt: Sonst würde aus „&amp;lt;“ erst „&lt;“ und dann „<“.
        private val entities = listOf(
            "&quot;" to "\"", "&#39;" to "'", "&apos;" to "'", "&lt;" to "<", "&gt;" to ">",
            "&nbsp;" to " ", "&shy;" to "", "&amp;" to "&",
        )

        /** RSS-Texte: HTML-Reste, Zeichenreferenzen und Leerraum glätten. */
        internal fun clean(text: String): String =
            entities.fold(text.replace(tag, " ")) { s, (entity, char) -> s.replace(entity, char) }
                .replace(space, " ")
                .trim()
    }
}
