// Symbols.kt: eigene Symbole als Vektoren (24 × 24). Keine Symbole von Apple.

package capital.bikinibottom.dvhub.ui.design

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.addPathNodes
import androidx.compose.ui.unit.dp

object Symbols {
    /** Linien; die Farbe gibt `Icon` vor. */
    private fun line(name: String, vararg paths: String): Lazy<ImageVector> = lazy {
        ImageVector.Builder("DVhub.$name", 24.dp, 24.dp, 24f, 24f).apply {
            for (path in paths) {
                addPath(
                    addPathNodes(path),
                    stroke = SolidColor(Color.Black), strokeLineWidth = 2f,
                    strokeLineCap = StrokeCap.Round, strokeLineJoin = StrokeJoin.Round,
                )
            }
        }.build()
    }

    private fun circle(x: Float, y: Float, r: Float) =
        "M${x - r} ${y}a$r $r 0 1 0 ${2 * r} 0a$r $r 0 1 0 ${-2 * r} 0"

    val Dashboard by line("Dashboard", "M4 18a9 9 0 1 1 16 0", "M12 14l4-5", "M11 14h2")
    val Market by line("Market", "M4 20V13", "M9.5 20V9", "M15 20v-5", "M20.5 20V5")
    val History by line("History", "M4 12a8 8 0 1 0 2.5-5.8L4 8.5", "M4 4v4.5h4.5", "M12 8v4.5l3 2")
    val News by line("News", "M4 5h13v14H6a2 2 0 0 1-2-2z", "M17 9h3v8a2 2 0 0 1-2 2h-1", "M7.5 9h6", "M7.5 12.5h6", "M7.5 16h4")
    val More by line("More", circle(5f, 12f, 1f), circle(12f, 12f, 1f), circle(19f, 12f, 1f))
    val Solar by line("Solar", circle(12f, 12f, 4f), "M12 2.5v2", "M12 19.5v2", "M2.5 12h2", "M19.5 12h2", "M5.3 5.3l1.4 1.4", "M17.3 17.3l1.4 1.4", "M18.7 5.3l-1.4 1.4", "M6.7 17.3l-1.4 1.4")
    val Battery by line("Battery", "M3 8h15v8H3z", "M21 11v2", "M6.5 11v2", "M10.5 11v2")
    val Home by line("Home", "M4 11l8-7 8 7", "M6 10v10h12V10", "M10 20v-6h4v6")
    val Grid by line("Grid", "M12 3l-5 18", "M12 3l5 18", "M6 8h12", "M8 13h8", "M9 8l7 13", "M15 8L8 21")
    val Car by line("Car", "M4 16v-4l2-5h12l2 5v4z", "M4 12h16", circle(7.5f, 16.5f, 1.5f), circle(16.5f, 16.5f, 1.5f))
    val Bolt by line("Bolt", "M13 2.5L5 14h6l-1 7.5L19 10h-6z")
    val Euro by line("Euro", "M18 6a7.5 7.5 0 1 0 0 12", "M3.5 10.5h9", "M3.5 13.5h9")
    val Calendar by line("Calendar", "M4 6h16v14H4z", "M4 10h16", "M8 3v4", "M16 3v4")
    val Plug by line("Plug", "M9 3v5", "M15 3v5", "M6 8h12v3a6 6 0 0 1-12 0z", "M12 17v4")
    val Stop by line("Stop", "M8 3h8l5 5v8l-5 5H8l-5-5V8z", "M8 12h8")
    val System by line("System", "M4 4h16v11H4z", "M9 20h6", "M12 15v5")
    val Plants by line("Plants", "M4 4h7v7H4z", "M13 4h7v7h-7z", "M4 13h7v7H4z", "M16.5 13.5v6", "M13.5 16.5h6")
    val Palette by line("Palette", circle(12f, 12f, 9f), "M12 3v18", "M12 8l7-1.5", "M12 12.5h9", "M12 17l6.5 1")
    val Info by line("Info", circle(12f, 12f, 9f), "M12 11v5.5", "M12 7.5v.01")
    val Warning by line("Warning", "M12 4L2.5 20h19z", "M12 10v4.5", "M12 17.2v.01")
    val Check by line("Check", "M5 12.5l4.5 4.5L19 7.5")
    val Close by line("Close", "M6 6l12 12", "M18 6L6 18")
    val Back by line("Back", "M20 12H5", "M11 6l-6 6 6 6")
    val Forward by line("Forward", "M9 5l7 7-7 7")
    val Refresh by line("Refresh", "M20 12a8 8 0 1 1-2.5-5.8L20 8.5", "M20 4v4.5h-4.5")
    val Lock by line("Lock", "M5 11h14v9H5z", "M8 11V8a4 4 0 0 1 8 0v3")
    val Camera by line("Camera", "M4 8V4h4", "M16 4h4v4", "M20 16v4h-4", "M8 20H4v-4", "M8 8h3v3H8z", "M13 13h3v3h-3z")
    val Clock by line("Clock", circle(12f, 12f, 9f), "M12 7v5.5l3.5 2")
    val Delete by line("Delete", "M5 7h14", "M9 7V4h6v3", "M7 7l1 13h8l1-13")
    val Edit by line("Edit", "M4 20l1-4L16.5 4.5l3 3L8 19z", "M14 7l3 3")
    val Add by line("Add", "M12 5v14", "M5 12h14")
    val Down by line("Down", "M5 9l7 7 7-7")
    val Equal by line("Equal", "M5 9.5h14", "M5 14.5h14")
    val Swap by line("Swap", "M8 19V5", "M4.5 8.5L8 5l3.5 3.5", "M16 5v14", "M12.5 15.5L16 19l3.5-3.5")
    val ThumbUp by line("ThumbUp", "M4 11h3v9H4z", "M7 11l4-8c1.5 0 2.5 1 2.5 2.5V9H19a1.5 1.5 0 0 1 1.5 1.8l-1.3 7.7A1.8 1.8 0 0 1 17.4 20H7")
    val ThumbDown by line("ThumbDown", "M4 13h3V4H4z", "M7 13l4 8c1.5 0 2.5-1 2.5-2.5V15H19a1.5 1.5 0 0 0 1.5-1.8l-1.3-7.7A1.8 1.8 0 0 0 17.4 4H7")
    val Plan by line("Plan", "M4 6h9", "M4 12h16", "M4 18h12", circle(17f, 6f, 1.5f))
    val NoLink by line("NoLink", "M3 3l18 18", "M5 12.5a10 10 0 0 1 4-2.4", "M13.5 9.7a10 10 0 0 1 5.5 2.8", "M9 16.2a4.5 4.5 0 0 1 5.5-.4", "M12 19.5v.01")
    val Frozen by line("Frozen", "M12 3v18", "M4.2 7.5l15.6 9", "M19.8 7.5l-15.6 9")
    val Bell by line("Bell", "M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z", "M10.5 21h3")
    val Share by line("Share", circle(6f, 12f, 2.2f), circle(17.5f, 5.5f, 2.2f), circle(17.5f, 18.5f, 2.2f), "M8 11l7.5-4.3", "M8 13l7.5 4.3")
    val Wind by line("Wind", "M3 9h10a2.7 2.7 0 1 0-2.7-2.7", "M3 13h15a2.7 2.7 0 1 1-2.7 2.7", "M3 17h7a2 2 0 1 1-2 2")
    val ArrowUp by line("ArrowUp", "M12 20V5", "M6 11l6-6 6 6")
    val ArrowDown by line("ArrowDown", "M12 4v15", "M6 13l6 6 6-6")
}
