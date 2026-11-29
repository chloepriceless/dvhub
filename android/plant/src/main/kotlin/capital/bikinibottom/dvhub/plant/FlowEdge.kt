// FlowEdge.kt: Richtung, Stärke und Herkunft im Energiefluss-Diagramm. Wie Insights.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LiveStatus
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min
import kotlin.math.sqrt

/**
 * Netto am Netzpunkt wie im Web-Leitstand (app.js updateFlowDiagram): + Bezug, − Einspeisung.
 * null, wenn einer der beiden Werte fehlt.
 */
val LiveStatus.gridNetW: Double?
    get() {
        val bought = gridImportW ?: return null
        val sold = gridExportW ?: return null
        return max(0.0, bought) - max(0.0, sold)
    }

/**
 * Ein Fluss zwischen einem Knoten und der Mitte. Alles läuft wie im Leitstand über die Mitte:
 * PV → Mitte, Mitte → Haus, Akku ↔ Mitte, Netz ↔ Mitte.
 */
data class FlowEdge(
    val node: Node,
    /** true: vom Knoten zur Mitte (PV, Entladen, Bezug), false: von der Mitte weg (Haus, Laden, Einspeisung). */
    val towardHub: Boolean,
    /** null: kein Messwert. */
    val watts: Double?,
    /**
     * Woher die Energie auf dieser Strecke stammt, als Anteile (Summe 1). Die Partikel tragen
     * die Farbe ihrer Quelle. Zum Haus laufen sie gemischt, wie im Web-Leitstand.
     */
    val sources: Map<Node, Double> = mapOf((if (node == Node.HOME) Node.GRID else node) to 1.0),
) {
    enum class Node { PV, BATTERY, GRID, HOME }

    val active: Boolean get() = watts != null && watts >= IDLE_W

    /**
     * Weg pro Sekunde als Anteil der Strecke. Wie im Web-Leitstand wächst das Tempo mit der
     * Wurzel der Leistung; für die kurzen Strecken auf dem Handy ist es schneller gestellt.
     */
    val speed: Double
        get() = if (watts == null || !active) 0.0 else min(0.6, 0.05 + 0.14 * sqrt(watts / 1000))

    /** Anzahl der Partikel: wie im Web-Leitstand proportional zur Leistung (18 je kW). */
    val particleCount: Int
        get() = if (watts == null || !active) 0 else rounded(watts / 1000 * 18).toInt().coerceIn(4, MAX_PARTICLES)

    /** Lage des i-ten Partikels zur Zeit `time` in Sekunden (0 … 1, 0 = am Knoten). */
    fun position(particle: Int, time: Double): Double {
        val rest = (time * speed + particle.toDouble() / max(1, particleCount)) % 1.0
        val along = if (rest < 0) rest + 1 else rest
        return if (towardHub) along else 1 - along
    }

    /**
     * Quelle eines Partikels. `rank` (0 … 1, je Partikel fest) fällt in die Anteile in der
     * Reihenfolge PV, Akku, Netz.
     */
    fun source(rank: Double): Node {
        var edge = 0.0
        for (n in SOURCE_ORDER) {
            edge += sources[n] ?: 0.0
            if (rank < edge) return n
        }
        return SOURCE_ORDER.lastOrNull { (sources[it] ?: 0.0) > 0 } ?: node
    }

    companion object {
        /** Unter dieser Leistung ruht ein Fluss (Messrauschen). */
        const val IDLE_W = 20.0

        /** Obergrenze der Partikel je Strecke (Zeichenaufwand auf dem Handy). */
        const val MAX_PARTICLES = 72

        private val SOURCE_ORDER = listOf(Node.PV, Node.BATTERY, Node.GRID)

        fun edges(status: LiveStatus): List<FlowEdge> {
            val pv = status.pvTotalW?.let { max(0.0, it) }
            val load = status.loadW?.let { max(0.0, it) }
            val battery = status.batteryPowerW
            val grid = status.gridNetW
            // Quellen in der Mitte: PV, entladender Akku, Netzbezug (netto).
            val fromPv = Node.PV to pv
            val fromBattery = Node.BATTERY to battery?.let { max(0.0, -it) }
            val fromGrid = Node.GRID to grid?.let { max(0.0, it) }
            val charging = battery != null && battery > 0
            val exporting = grid != null && grid < 0
            return listOf(
                FlowEdge(Node.PV, towardHub = true, watts = pv),
                edge(Node.HOME, towardHub = false, load, shares(fromPv, fromBattery, fromGrid)),
                // Beim Laden fließt die Energie von der Mitte in den Akku, aus PV und Netz.
                edge(
                    Node.BATTERY, towardHub = battery != null && battery < 0, battery?.let(::abs),
                    if (charging) shares(fromPv, fromGrid) else null,
                ),
                // Die Einspeisung kommt aus PV und Akku.
                edge(
                    Node.GRID, towardHub = !exporting, grid?.let(::abs),
                    if (exporting) shares(fromPv, fromBattery) else null,
                ),
            )
        }

        private fun edge(node: Node, towardHub: Boolean, watts: Double?, sources: Map<Node, Double>?) =
            if (sources == null) FlowEdge(node, towardHub, watts) else FlowEdge(node, towardHub, watts, sources)

        private fun shares(vararg parts: Pair<Node, Double?>): Map<Node, Double>? {
            val known = parts.mapNotNull { (node, watts) -> watts?.takeIf { it > 0 }?.let { node to it } }
            val total = known.sumOf { it.second }
            return if (total > 0) known.associate { (node, watts) -> node to watts / total } else null
        }
    }
}
