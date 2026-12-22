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
        assertEquals("nur Nullen: trotzdem eine Achse", 1.0, AxisTicks.fit(listOf(0.0)).max, 1e-9)
        assertEquals(1.0, AxisTicks.fit(emptyList()).max, 1e-9)
        assertEquals(100.0, AxisTicks.fit(listOf(100.0)).max, 1e-9)
    }
}
