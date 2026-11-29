// Text.kt: übersetzbare Texte ohne Android-Abhängigkeit.
//
// Ausgangssprache ist Deutsch. Der deutsche Wortlaut ist der Schlüssel, wie in den
// String-Katalogen der iPhone-App (ios/…/Localizable.xcstrings). Eine Übersetzung
// setzt `Texts.translator`; ohne Eintrag bleibt es beim deutschen Text.
// Platzhalter: `%@` der Reihe nach oder `%1$@` mit Nummer.

package capital.bikinibottom.dvhub.link

object Texts {
    @Volatile
    var translator: (String) -> String? = { null }
}

private val placeholder = Regex("""%(?:(\d+)\$)?@""")

fun tr(key: String, vararg args: Any?): String {
    val pattern = Texts.translator(key) ?: key
    if (args.isEmpty()) return pattern
    var next = 0
    return placeholder.replace(pattern) { m ->
        val index = m.groupValues[1].toIntOrNull()?.minus(1) ?: next++
        args.getOrNull(index)?.toString() ?: m.value
    }
}
