package capital.bikinibottom.dvhub.plant

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AxisTicksTest {
    @Test
    fun roundStepsAlwaysIncludingZero() {
        assertEquals(listOf(0.0, 2.0, 4.0, 6.0, 8.0), AxisTicks.fit(listOf(1.0, 7.3)).values)
        assertEquals(listOf(-2.0, 0.0, 2.0, 4.0), AxisTicks.fit(listOf(-1.0, 4.0)).values)
        val small = AxisTicks.fit(listOf(0.0, 0.31))
        assertEquals(1, small.digits)
        assertTrue(small.max >= 0.31)
        assertEquals("2,5 und 7,5 brauchen eine Nachkommastelle", 1, AxisTicks(0.0, 10.0, 2.5).digits)
        assertEquals(2, AxisTicks(0.0, 1.0, 0.25).digits)
        assertEquals(0, AxisTicks(0.0, 50.0, 25.0).digits)
        assertEquals("nur Nullen: trotzdem eine Achse", 1.0, AxisTicks.fit(listOf(0.0)).max, 1e-9)
        assertEquals(1.0, AxisTicks.fit(emptyList()).max, 1e-9)
        assertEquals(100.0, AxisTicks.fit(listOf(100.0)).max, 1e-9)
    }

    /** Große Schrift auf niedrigem Diagramm: Zahlen überdecken sich nicht. */
    @Test
    fun onlyAsManyLabelsAsFit() {
        val price = AxisTicks(0.0, 60.0, 20.0)
        assertEquals(listOf(0.0, 20.0, 40.0, 60.0), price.labelled(4))
        assertEquals(listOf(0.0, 40.0), price.labelled(3))
        assertEquals(listOf(0.0), price.labelled(0))
        assertEquals("die Nulllinie bleibt beschriftet", listOf(-30.0, 0.0, 30.0), AxisTicks(-30.0, 30.0, 10.0).labelled(3))
    }
}
