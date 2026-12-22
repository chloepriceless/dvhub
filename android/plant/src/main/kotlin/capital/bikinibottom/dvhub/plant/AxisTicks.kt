// AxisTicks.kt: runde Werte für eine Zahlenachse.

package capital.bikinibottom.dvhub.plant

import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.floor
import kotlin.math.log10
import kotlin.math.pow

/** Achse von `min` bis `max` mit runden Schritten. Die Nulllinie gehört immer dazu. */
data class AxisTicks(val min: Double, val max: Double, val step: Double) {
    val values: List<Double>
        get() = (Math.round(min / step)..Math.round(max / step)).map { it * step }

    /** Werte, die beschriftet werden, wenn nur `room` Zahlen untereinander passen. Die 0 bleibt dabei. */
    fun labelled(room: Int): List<Double> {
        val every = ceil(values.size / maxOf(room, 1).toDouble()).toLong()
        return values.filter { Math.round(it / step) % every == 0L }
    }

    /** Nachkommastellen, die eine Beschriftung braucht. */
    val digits: Int
        get() = (0..6).firstOrNull { d -> (step * 10.0.pow(d)).let { abs(it - Math.round(it)) < 1e-6 } } ?: 6

    companion object {
        fun fit(values: Iterable<Double>, count: Int = 4): AxisTicks {
            val known = values.filter { it.isFinite() }
            val low = minOf(0.0, known.minOrNull() ?: 0.0)
            val high = maxOf(0.0, known.maxOrNull() ?: 0.0)
            val span = (high - low).takeIf { it > 1e-9 } ?: 1.0
            val raw = span / count
            val power = 10.0.pow(floor(log10(raw)))
            val step = listOf(1.0, 2.0, 2.5, 5.0, 10.0).map { it * power }.first { it >= raw - 1e-12 }
            val bottom = floor(low / step + 1e-9) * step
            val top = ceil(high / step - 1e-9) * step
            return AxisTicks(bottom, if (abs(top - bottom) < 1e-12) bottom + step * count else top, step)
        }
    }
}
