package capital.bikinibottom.dvhub.ui

import androidx.compose.ui.graphics.Color
import capital.bikinibottom.dvhub.plant.EnergyParty
import capital.bikinibottom.dvhub.ui.market.EnergySeries
import capital.bikinibottom.dvhub.ui.market.PriceEnergyColors
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.cbrt
import kotlin.math.pow
import kotlin.math.sqrt

/** Farben von „Preis und Energie“, Maßstab wie ios/docs/ANSICHTEN.md „Farben“ und ChartColorTests.swift. */
class PriceEnergyColorTest {
    private fun colors(dark: Boolean): Map<String, Color> = mapOf(
        "Solar" to PriceEnergyColors.series(EnergySeries.SOLAR, dark),
        "Haus" to PriceEnergyColors.series(EnergySeries.HOME, dark),
        "Akku" to PriceEnergyColors.series(EnergySeries.BATTERY, dark),
        "Netzbezug" to PriceEnergyColors.series(EnergySeries.GRID_IMPORT, dark),
        "Einspeisung" to PriceEnergyColors.series(EnergySeries.GRID_EXPORT, dark),
        "Börse" to PriceEnergyColors.exchange(dark),
        "Bezug" to PriceEnergyColors.imported(dark),
    )

    /** Karten beider Apps hinter dem Diagramm, dazu die ungünstigsten gemessenen Stellen der iOS-Karten. */
    private fun cards(dark: Boolean) =
        if (dark) listOf(0x0E1830, 0x27303F, 0x27394B, 0x2F3B4D) else listOf(0xFFFFFF, 0xDEE2E9, 0xD5DBE6)

    /** Netzbezug über null rot, Einspeisung darunter blau; alle anderen Seiten haben je Richtung dieselbe Farbe. */
    @Test
    fun gridBarsTakeTheColorOfTheirDirection() {
        assertEquals(EnergySeries.GRID_IMPORT, EnergySeries.of(EnergyParty.GRID, isSource = true))
        assertEquals(EnergySeries.GRID_EXPORT, EnergySeries.of(EnergyParty.GRID, isSource = false))
        for (p in EnergyParty.entries - EnergyParty.GRID) {
            assertEquals(EnergySeries.of(p, true), EnergySeries.of(p, false))
        }
        assertEquals(Color(0xFFC31D41), PriceEnergyColors.series(EnergySeries.GRID_IMPORT, false))
        assertEquals(Color(0xFFFF8B8B), PriceEnergyColors.series(EnergySeries.GRID_IMPORT, true))
        assertEquals(Color(0xFF3675EC), PriceEnergyColors.series(EnergySeries.GRID_EXPORT, false))
        assertEquals(Color(0xFF4D8DEB), PriceEnergyColors.series(EnergySeries.GRID_EXPORT, true))
    }

    private fun linear(c: Color) = listOf(c.red, c.green, c.blue).map {
        val x = it.toDouble()
        if (x <= 0.04045) x / 12.92 else ((x + 0.055) / 1.055).pow(2.4)
    }

    private fun contrast(a: Color, b: Color): Double {
        fun y(c: Color) = linear(c).let { 0.2126 * it[0] + 0.7152 * it[1] + 0.0722 * it[2] }
        return (maxOf(y(a), y(b)) + 0.05) / (minOf(y(a), y(b)) + 0.05)
    }

    @Test
    fun everySeriesIsOpaqueOwnColoredAndStandsOutOnEveryCard() {
        for (dark in listOf(false, true)) {
            val all = colors(dark)
            assertEquals("zwei Reihen mit derselben Farbe", all.size, all.values.toSet().size)
            for ((name, color) in all) {
                assertEquals(name, 1f, color.alpha)
                for (hex in cards(dark)) {
                    val ratio = contrast(color, Color(0xFF000000 or hex.toLong()))
                    // Netzbezug hält laut ANSICHTEN.md auf jeder Karte mindestens 4,2:1.
                    val least = if (name == "Netzbezug") 4.2 else 3.0
                    assertTrue("$name auf ${hex.toString(16)}: $ratio", ratio >= least)
                }
            }
        }
    }

    /**
     * Abstand zweier Farben (OKLab × 100), auch so, wie sie bei Protan- und Deutanopie erscheinen
     * (Machado 2009, volle Stärke).
     */
    private fun distance(a: Color, b: Color, sight: List<List<Double>>): Double {
        fun lab(c: Color): List<Double> {
            val l = linear(c)
            val s = sight.map { row -> row.indices.sumOf { row[it] * l[it] }.coerceIn(0.0, 1.0) }
            val x = cbrt(0.4122214708 * s[0] + 0.5363325363 * s[1] + 0.0514459929 * s[2])
            val y = cbrt(0.2119034982 * s[0] + 0.6806995451 * s[1] + 0.1073969566 * s[2])
            val z = cbrt(0.0883024619 * s[0] + 0.2817188376 * s[1] + 0.6299787005 * s[2])
            return listOf(
                0.2104542553 * x + 0.793617785 * y - 0.0040720468 * z,
                1.9779984951 * x - 2.428592205 * y + 0.4505937099 * z,
                0.0259040371 * x + 0.7827717662 * y - 0.808675766 * z,
            )
        }
        return 100 * sqrt(lab(a).zip(lab(b)).sumOf { (p, q) -> (p - q) * (p - q) })
    }

    /**
     * Netzbezug ist von jedem anderen Balken auch bei Farbfehlsichtigkeit zu unterscheiden (mindestens 15, dabei
     * mindestens 6 mit zweitem Merkmal: Legende und Werte als Text) und von beiden Preislinien (mindestens 8).
     */
    @Test
    fun gridImportKeepsItsDistance() {
        val normal = listOf(listOf(1.0, 0.0, 0.0), listOf(0.0, 1.0, 0.0), listOf(0.0, 0.0, 1.0))
        val protan = listOf(
            listOf(0.152286, 1.052583, -0.204868), listOf(0.114503, 0.786281, 0.099216), listOf(-0.003882, -0.048116, 1.051998),
        )
        val deutan = listOf(
            listOf(0.367322, 0.860646, -0.227968), listOf(0.280085, 0.672501, 0.047413), listOf(-0.011820, 0.042940, 0.968881),
        )
        for (dark in listOf(false, true)) {
            val all = colors(dark)
            val red = all.getValue("Netzbezug")
            for ((name, other) in all - "Netzbezug") {
                val line = name == "Börse" || name == "Bezug"
                val seen = distance(red, other, normal)
                assertTrue("Netzbezug gegen $name: $seen", seen >= if (line) 8 else 15)
                for (sight in listOf(protan, deutan)) {
                    val weak = distance(red, other, sight)
                    assertTrue("Netzbezug gegen $name, farbfehlsichtig: $weak", weak >= if (line) 8 else 6)
                }
            }
        }
    }
}
