// DetailScreen.kt: Detailwerte hinter dem Überblick: PV, Akku, Netz, Haus, Heute (Geld), Zustand.
// Wie DetailViews.swift. Zusatzwerte kommen alle fünf Sekunden aus /api/status.

package capital.bikinibottom.dvhub.ui.dashboard

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.Connection
import capital.bikinibottom.dvhub.core.PlantExtras
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxEvent
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.plant.DayCourse
import capital.bikinibottom.dvhub.plant.FlowEdge
import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryFigures
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.HistorySummary
import capital.bikinibottom.dvhub.plant.SetpointOrigin
import capital.bikinibottom.dvhub.plant.StatusDetail
import capital.bikinibottom.dvhub.plant.gridNetW
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.Area
import capital.bikinibottom.dvhub.ui.KeepExtras
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.CardGrid
import capital.bikinibottom.dvhub.ui.design.ChartLine
import capital.bikinibottom.dvhub.ui.design.ChartPoint
import capital.bikinibottom.dvhub.ui.design.DayChartCard
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.ShareBar
import capital.bikinibottom.dvhub.ui.design.SharePart
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.rememberNow
import kotlinx.coroutines.delay
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import kotlin.math.abs

private typealias ValueRows = MutableList<@Composable () -> Unit>

/** Was alle Detailseiten brauchen. `day`: Tageswerte der Historie, null solange sie fehlen. */
private class Details(val state: PlantUiState, val day: HistorySummary?, val now: Instant, val zone: ZoneId) {
    val status = state.displayStatus ?: LiveStatus()
    val detail = state.detail ?: StatusDetail()
    val today = detail.today(now)
    val date: LocalDate = now.atZone(zone).toLocalDate()
    fun kpi(key: String): Double? = day?.kpi(key)
    fun series(key: String) = state.extras.course(key, date)
}

@Composable
fun DetailScreen(
    area: Area,
    controller: SystemController,
    state: PlantUiState,
    padding: PaddingValues,
    openHistory: () -> Unit,
) {
    KeepExtras(controller, state.isOnline)
    val now by rememberNow()
    val zone = ZoneId.systemDefault()
    val date = now.atZone(zone).toLocalDate()
    var day by remember(controller, date) { mutableStateOf<HistorySummary?>(null) }
    // Die Historie für sich: Rechnet die Anlage lange, laufen die Live-Werte trotzdem.
    LaunchedEffect(controller, date, state.isOnline) {
        if (!state.isOnline) return@LaunchedEffect
        (controller.history(HistoryPeriod.DAY, date.toString(), zone) as? HistoryAnswer.Ok)?.let { day = it.summary }
    }
    LaunchedEffect(controller, date, state.isOnline) {
        if (!state.isOnline) return@LaunchedEffect
        while (true) {
            controller.refreshDetail(maxAgeSeconds = 4)
            delay(5_000)
        }
    }
    val d = Details(state, day, now, zone)
    AuroraPage(padding, Modifier.testTag("detail.${area.name.lowercase()}")) { wide ->
        if (!state.isOnline) {
            NoticeBanner(
                tr("Keine Verbindung zur Anlage – Detailwerte zeigen den letzten bekannten Stand."), icon = Symbols.NoLink,
            )
        }
        when (area) {
            Area.PV -> Pv(d, wide)
            Area.BATTERY -> Battery(d, wide)
            Area.GRID -> Grid(d, wide)
            Area.HOME -> Home(d)
            Area.MONEY -> Money(d, wide, openHistory)
            else -> State(d, wide)
        }
    }
}

// ── Seiten ──────────────────────────────────────────────────────────────────

@Composable
private fun ColumnScope.Pv(d: Details, wide: Boolean) {
    val c = Brand.colors
    Hero(tr("Erzeugung jetzt"), Symbols.Solar, c.pv, Format.power(d.status.pvTotalW), todayText(d.kpi("pvKwh")))
    PowerCourseCard(tr("Leistung heute"), d, c.pv, Course(tr("PV"), DayCourse.PV, c.pv, area = true))
    CardGrid(
        wide,
        listOf(
            { m ->
                GlassCard(m, tint = c.pv) {
                    Eyebrow(tr("Wohin geht der Solarstrom?"), tint = c.pv)
                    ShareBar(
                        listOf(
                            SharePart(tr("Haus"), d.detail.solarDirectUseW, c.home),
                            SharePart(tr("Akku"), d.detail.solarToBatteryW, c.battery),
                            SharePart(tr("Netz"), d.detail.solarToGridW, c.grid),
                        ),
                        Format::power,
                    )
                }
            },
            { m ->
                RowsCard(tr("Quellen"), m) {
                    row(tr("Gesamt"), Format.power(d.detail.pvTotalW ?: d.status.pvTotalW), c.pv)
                    d.detail.pvDcW?.let { row(tr("DC-gekoppelt"), Format.power(it), hint = tr("Laderegler am Akku")) }
                    d.detail.pvAcW?.let { row(tr("AC-gekoppelt"), Format.power(it), hint = tr("PV-Wechselrichter")) }
                    phases(tr("AC-PV"), d.detail.pvAcPhasesW)
                    phases(tr("AC-PV 2"), d.detail.pvAc2PhasesW)
                }
            },
        ),
    )
    if (d.day != null) {
        RowsCard(tr("Heute")) {
            row(tr("Erzeugt"), Format.energy(d.kpi("pvKwh")), c.pv)
            row(tr("Direkt verbraucht"), Format.energy(d.kpi("solarDirectUseKwh")))
            row(tr("In den Akku"), Format.energy(d.kpi("solarToBatteryKwh")))
            row(tr("Eingespeist"), Format.energy(d.kpi("solarToGridKwh")))
            peak(d, DayCourse.PV)
            d.day.selfUsePct?.let {
                row(tr("Eigenverbrauch"), Format.percent(it), hint = tr("Anteil der Erzeugung, der nicht eingespeist wurde"))
            }
            d.kpi("curtailedPvKwh")?.takeIf { it > 0.05 }?.let { row(tr("Abgeregelt"), Format.energy(it), c.orange) }
        }
    }
}

@Composable
private fun ColumnScope.Battery(d: Details, wide: Boolean) {
    val c = Brand.colors
    val w = d.status.batteryPowerW
    val minSoc = d.status.minSocPct ?: d.detail.minSocPct
    Hero(
        tr("Ladestand"), Symbols.Battery, c.battery, Format.percent(d.status.soc),
        listOfNotNull(StatusText.battery(d.status), minSoc?.let { tr("Min-SoC %@", Format.percent(it)) }).joinToString(" · "),
    )
    val soc = d.series(DayCourse.SOC)
    DayChartCard(
        tr("Ladestand heute"), "%",
        listOf(ChartLine(tr("Ladestand"), c.battery, listOf(soc.map { ChartPoint(it.at, it.value) }), area = true)),
        dayDomain(d.date, d.zone), d.zone, tint = c.battery, range = AxisTicks(0.0, 100.0, 25.0), threshold = minSoc, digits = 0,
    )
    PowerCourseCard(
        tr("Leistung heute"), d, c.battery, Course(tr("Laden (+) / Entladen (−)"), DayCourse.BATTERY, c.cyan, area = true),
    )
    CardGrid(
        wide,
        listOf(
            { m ->
                RowsCard(tr("Jetzt"), m) {
                    row(tr("Ladestand"), Format.percent(d.status.soc), c.battery)
                    row(tr("Leistung"), Format.signedPower(w), hint = tr("+ lädt, − entlädt"))
                    row(tr("Min-SoC"), Format.percent(minSoc), hint = tr("Darunter entlädt DVhub nicht"))
                    d.detail.activeMinSocPct?.let { row(tr("Min-SoC laut Zeitplan"), Format.percent(it)) }
                    d.detail.maxDischargeW?.let {
                        row(
                            tr("Max. Entladung"),
                            if (it < 0) tr("unbegrenzt") else if (it == 0.0) tr("halten (0 W)") else Format.power(it),
                        )
                    }
                    d.detail.secondSocPct?.let {
                        row(tr("Zweiter Akku"), "${Format.percent(it)} · ${Format.signedPower(d.detail.secondBatteryW)}")
                    }
                }
            },
            { m ->
                GlassCard(m, tint = c.battery) {
                    if ((w ?: 0.0) >= 0) {
                        Eyebrow(tr("Womit wird geladen?"), tint = c.battery)
                        ShareBar(
                            listOf(
                                SharePart(tr("Solar"), d.detail.solarToBatteryW, c.pv),
                                SharePart(tr("Netz"), d.detail.gridToBatteryW, c.red),
                            ),
                            Format::power,
                        )
                    } else {
                        Eyebrow(tr("Wohin entlädt der Akku?"), tint = c.battery)
                        ShareBar(
                            listOf(
                                SharePart(tr("Haus"), d.detail.batteryDirectUseW, c.home),
                                SharePart(tr("Netz"), d.detail.batteryToGridW, c.grid),
                            ),
                            Format::power,
                        )
                    }
                }
            },
        ),
    )
    if (d.day != null) {
        RowsCard(tr("Heute")) {
            row(tr("Geladen"), Format.energy(d.kpi("batteryChargeKwh")), c.battery)
            row(tr("davon aus dem Netz"), Format.energy(d.kpi("gridToBatteryKwh")))
            row(tr("Entladen"), Format.energy(d.kpi("batteryDischargeKwh")))
            d.kpi("cycles")?.let { row(tr("Zyklen"), Format.number(it, 2)) }
            if (soc.isNotEmpty()) {
                row(tr("Tief und Hoch"), "${Format.percent(soc.minOf { it.value })} – ${Format.percent(soc.maxOf { it.value })}")
            }
        }
    }
}

@Composable
private fun ColumnScope.Grid(d: Details, wide: Boolean) {
    val c = Brand.colors
    val s = d.status
    val exporting = (s.gridNetW ?: 0.0) < 0
    Hero(
        tr("%@ jetzt", StatusText.gridCaption(s)), Symbols.Grid, if (exporting) c.cyan else c.grid, Format.power(s.gridNetW),
        s.gridSetpointW?.let { tr("Sollwert %@", Format.signedPower(it)) },
    )
    PowerCourseCard(
        tr("Netz heute"), d, c.grid,
        Course(tr("Einspeisung"), DayCourse.EXPORT, c.cyan, area = true), Course(tr("Bezug"), DayCourse.IMPORT, c.red, area = true),
    )
    val controls = s.controls
    CardGrid(
        wide,
        buildList {
            add { m ->
                RowsCard(tr("Jetzt"), m) {
                    row(tr("Bezug"), Format.power(s.gridImportW), c.red.takeIf { (s.gridImportW ?: 0.0) > FlowEdge.IDLE_W })
                    row(tr("Einspeisung"), Format.power(s.gridExportW), c.cyan.takeIf { (s.gridExportW ?: 0.0) > FlowEdge.IDLE_W })
                    row(
                        tr("Sollwert am Netzpunkt"), Format.signedPower(s.gridSetpointW ?: d.detail.gridSetpointW),
                        hint = tr("− heißt: so viel soll eingespeist werden"),
                    )
                    d.detail.activeSetpointW?.let {
                        val origin = SetpointOrigin.from(d.detail.activeSetpointSource)?.title
                        row(tr("Vorgabe von DVhub"), Format.signedPower(it), hint = origin)
                    }
                    d.detail.gridTotalW?.let {
                        row(tr("Zähler gesamt"), Format.signedPower(d.detail.gridPhaseAsImport(it)), hint = tr("+ Bezug, − Einspeisung"))
                    }
                    phases(tr("Zähler"), d.detail.gridPhasesW.map { it?.let(d.detail::gridPhaseAsImport) }, signed = true)
                }
            }
            if (d.detail.gridVoltagesV.any { it != null }) add { m ->
                RowsCard(tr("Netzspannung"), m) {
                    d.detail.gridVoltagesV.forEachIndexed { i, v -> if (v != null) row("L${i + 1}", "${Format.number(v)} V") }
                    d.detail.gridFrequencyHz?.let { row(tr("Frequenz"), "${Format.number(it, 2)} Hz") }
                }
            }
            val limits = limitRows(controls, c.orange)
            if (limits.isNotEmpty()) add { m ->
                GlassCard(m, tint = c.orange) {
                    Eyebrow(tr("Begrenzungen"), tint = c.orange)
                    Rows(limits)
                }
            }
        },
    )
    RowsCard(tr("Heute")) {
        row(tr("Bezogen"), Format.energy(d.today.importKwh ?: d.kpi("importKwh")), c.red)
        row(tr("Eingespeist"), Format.energy(d.today.exportKwh ?: d.kpi("exportKwh")), c.cyan)
        prices(d)
    }
}

private fun limitRows(controls: LiveStatus.Controls?, tint: Color): List<@Composable () -> Unit> = buildList {
    controls?.dv?.takeIf { it.curtailed == true }?.let {
        row(tr("Direktvermarkter regelt ab"), it.limitPct?.let(Format::percent) ?: tr("aktiv"), tint)
    }
    if (controls?.negativePrice?.active == true) row(tr("Negativpreis-Schutz"), tr("aktiv"), tint)
    controls?.feedInLimit?.limitW?.let { row(tr("Einspeisegrenze"), Format.power(it)) }
    if (controls?.feedInLimit?.blocked == true) row(tr("Einspeisung"), tr("gesperrt"), tint)
    controls?.p14a?.takeIf { it.active == true }?.let {
        row(tr("§14a-Begrenzung"), it.limitW?.let(Format::power) ?: tr("aktiv"), tint)
    }
}

@Composable
private fun ColumnScope.Home(d: Details) {
    val c = Brand.colors
    val load = d.state.extras.loadKey(d.date)
    Hero(tr("Verbrauch jetzt"), Symbols.Home, c.home, Format.power(d.status.loadW), todayText(d.kpi("loadKwh")))
    GlassCard(tint = c.home) {
        Eyebrow(tr("Woher kommt der Strom?"), tint = c.home)
        ShareBar(
            listOf(
                SharePart(tr("Solar"), d.detail.solarDirectUseW, c.pv),
                SharePart(tr("Akku"), d.detail.batteryDirectUseW, c.battery),
                SharePart(tr("Netz"), d.detail.gridDirectUseW, c.red),
            ),
            Format::power,
        )
    }
    PowerCourseCard(tr("Verbrauch heute"), d, c.home, Course(tr("Haus"), load, c.home, area = true), Course(tr("PV"), DayCourse.PV, c.pv))
    if (d.day != null) {
        GlassCard {
            Eyebrow(tr("Heute"), icon = Symbols.Calendar, tint = c.text2)
            ShareBar(
                listOf(
                    SharePart(tr("Solar"), d.kpi("solarDirectUseKwh"), c.pv),
                    SharePart(tr("Akku"), d.kpi("batteryDirectUseKwh"), c.battery),
                    SharePart(tr("Netz"), d.kpi("gridDirectUseKwh"), c.red),
                ),
                Format::energy,
            )
            Rows(
                buildList {
                    row(tr("Verbraucht"), Format.energy(d.kpi("loadKwh")), c.home)
                    d.day.autarkyPct?.let { row(tr("Autarkie"), Format.percent(it), c.green, tr("Anteil, der nicht aus dem Netz kam")) }
                    peak(d, load)
                },
            )
        }
    }
}

@Composable
private fun ColumnScope.Money(d: Details, wide: Boolean, openHistory: () -> Unit) {
    val c = Brand.colors
    val net = d.today.netEur
    val tint = if (net == null || net >= 0) c.money else c.red
    Hero(
        tr("Heute netto"), Symbols.Euro, tint, Format.signedEuro(net),
        if (net == null) tr("kein Zählerwert") else if (net >= 0) tr("verdient") else tr("gekostet"),
        color = if (net == null) c.text else tint,
    )
    CardGrid(
        wide,
        listOf(
            { m ->
                GlassCard(m, tint = c.money) {
                    Eyebrow(tr("Erlöse"), icon = Symbols.ArrowUp, tint = c.money)
                    MetricValue(Format.euro(d.today.revenueEur), color = c.money)
                    Rows(
                        buildList {
                            row(tr("Eingespeist"), Format.energy(d.today.exportKwh ?: d.kpi("exportKwh")))
                            d.kpi("exportPvRevenueEur")?.let { row(tr("aus Solar"), Format.euro(it)) }
                            d.kpi("exportBatteryRevenueEur")?.takeIf { abs(it) > 0.004 }?.let { row(tr("aus dem Akku"), Format.euro(it)) }
                            d.kpi("marketPremiumEur")?.takeIf { abs(it) > 0.004 }?.let { row(tr("Marktprämie"), Format.euro(it)) }
                            d.detail.spotNowCtKwh?.let { row(tr("Börsenpreis jetzt"), Format.ct(it)) }
                        },
                    )
                }
            },
            { m ->
                GlassCard(m, tint = c.red) {
                    Eyebrow(tr("Kosten"), icon = Symbols.ArrowDown, tint = c.red)
                    MetricValue(Format.euro(d.today.costEur), color = c.red)
                    Rows(
                        buildList {
                            row(tr("Bezogen"), Format.energy(d.today.importKwh ?: d.kpi("importKwh")))
                            d.detail.importPriceNowCtKwh?.let { row(tr("Mein Bezugspreis jetzt"), Format.ct(it)) }
                            d.kpi("avoidedImportGrossEur")?.let {
                                row(tr("Vermiedener Bezug"), Format.euro(it), c.money, tr("Was der Eigenverbrauch am Netz gekostet hätte"))
                            }
                        },
                    )
                }
            },
        ),
    )
    // Aufsummiert aus den Viertelstunden: Einnahmen minus Netzbezug wie die Zahl darüber.
    var sum = 0.0
    val curve = d.day?.rows.orEmpty().mapNotNull { r ->
        val at = r.date ?: return@mapNotNull null
        sum += HistoryFigures(r.values).netEurUnrounded ?: return@mapNotNull null
        ChartPoint(at, sum)
    }
    if (curve.isNotEmpty()) {
        DayChartCard(
            tr("Ergebnis über den Tag"), "€", listOf(ChartLine(tr("Netto"), c.money, listOf(curve), area = true)),
            d.day?.dayDomain ?: dayDomain(d.date, d.zone), d.zone, tint = c.money, digits = 2,
        )
    }
    OutlinedButton(openHistory, Modifier.fillMaxWidth().testTag("openHistory")) {
        Text(tr("Woche, Monat und Jahr in der Historie"))
    }
    Text(
        tr("Tageswerte nach den Zählern und Preisen in DVhub; die Abrechnung des Direktvermarkters kann abweichen."),
        color = c.text2, style = MaterialTheme.typography.bodySmall,
    )
}

@Composable
private fun State(d: Details, wide: Boolean) {
    val c = Brand.colors
    val state = d.state
    CardGrid(
        wide,
        buildList {
            add { m -> StateCard(d.status, m) }
            if (d.detail.alarms.isNotEmpty() || d.detail.alarmsStale) add { m ->
                GlassCard(m, tint = c.red) {
                    Eyebrow(tr("Alarme der Anlage"), icon = Symbols.Bell, tint = c.red)
                    if (d.detail.alarmsStale) {
                        Text(
                            tr("Die Alarm-Abfrage ist veraltet – der letzte Stand ist nicht verlässlich."),
                            Modifier.padding(vertical = 6.dp), c.orange, style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                    Rows(
                        buildList {
                            for (a in d.detail.alarms) {
                                val severe = (a.severity ?: 2) >= 2
                                row(a.label, if (severe) tr("Alarm") else tr("Warnung"), if (severe) c.red else c.orange)
                            }
                        },
                    )
                }
            }
            if (d.detail.warnings.isNotEmpty()) add { m ->
                GlassCard(m, tint = c.orange) {
                    Eyebrow(tr("Hinweise von DVhub"), icon = Symbols.Info, tint = c.orange)
                    for (w in d.detail.warnings) Text(w, Modifier.padding(top = 8.dp), style = MaterialTheme.typography.bodyMedium)
                }
            }
            add { m ->
                RowsCard(tr("Verbindung"), m) {
                    row(tr("Weg"), routeText(state.connection))
                    row(tr("DVhub-Version"), state.boxVersion ?: d.status.version ?: Format.NONE)
                    row(tr("Rechte dieses Geräts"), if (state.canControl) tr("Anzeigen und steuern") else tr("Nur anzeigen"))
                    state.displayAt?.let { row(tr("Letzter Stand"), Format.dateTime(it)) }
                }
            }
            add { m ->
                GlassCard(m.testTag("eventsList"), tint = c.violet) {
                    Eyebrow(tr("Meldungen"), icon = Symbols.Bell, tint = c.violet)
                    if (state.mailbox.events.isEmpty()) {
                        Text(
                            tr("Keine Meldungen. Wechsel bei Alarmen und Not-Halt landen hier – auch wenn die App zu war."),
                            Modifier.padding(top = 8.dp), c.text2, style = MaterialTheme.typography.bodyMedium,
                        )
                    }
                    Rows(buildList { for (e in state.mailbox.events) row(e.text, Format.dateTime(e.at)) })
                }
            }
        },
    )
}

private fun routeText(connection: Connection): String = when (connection) {
    is Connection.Online -> when (connection.route) {
        LinkRoute.Kind.DEMO -> tr("Demo – im Gerät, ohne Netz")
        LinkRoute.Kind.LAN -> tr("Heimnetz, direkt")
        LinkRoute.Kind.RELAY -> tr("Relay, Ende zu Ende verschlüsselt")
    }
    Connection.Connecting -> tr("verbindet …")
    is Connection.BoxOffline -> tr("Anlage nicht erreichbar")
    is Connection.Offline -> tr("keine Verbindung")
    Connection.Idle -> tr("getrennt")
}

@Composable
private fun StateLine(text: String, icon: ImageVector, tint: Color) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(icon, null, Modifier.size(18.dp), tint)
        Text(text, color = Brand.colors.text, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun StateCard(s: LiveStatus, modifier: Modifier) {
    val c = Brand.colors
    val alarms = s.alarmsActive
    val tint = when {
        s.emergencyStop == true || (alarms ?: 0) > 0 -> c.red
        s.telemetryFrozen == true || s.alarmsStale == true || alarms == null -> c.orange
        else -> c.green
    }
    GlassCard(modifier.testTag("stateCard"), tint = tint) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Eyebrow(tr("Zustand"), icon = Symbols.Info, tint = tint)
            if (s.emergencyStop == true) StateLine(tr("Not-Halt aktiv"), Symbols.Stop, c.red)
            when {
                // Ohne Angabe nie „Keine Alarme“ behaupten.
                alarms == null -> StateLine(tr("Alarme: keine Angabe"), Symbols.Info, c.orange)
                alarms == 0 -> StateLine(tr("Keine Alarme"), Symbols.Check, c.green)
                else -> StateLine(MailboxEvent.text(alarms, false), Symbols.Warning, c.red)
            }
            if (s.alarmsStale == true) StateLine(tr("Alarm-Überwachung veraltet"), Symbols.Clock, c.orange)
            if (s.telemetryFrozen == true) StateLine(tr("Messwerte eingefroren"), Symbols.Clock, c.orange)
            s.controls?.dv?.takeIf { it.curtailed == true }?.let { dv ->
                val limit = dv.limitPct?.let { " (${Format.percent(it)})" }.orEmpty()
                StateLine(tr("Abregelung durch Direktvermarkter%@", limit), Symbols.ArrowDown, c.orange)
            }
            if (s.controls?.negativePrice?.active == true) StateLine(tr("Negativpreis-Schutz aktiv"), Symbols.Euro, c.orange)
            if (s.controls?.p14a?.active == true) StateLine(tr("§14a-Begrenzung aktiv"), Symbols.Plug, c.orange)
            if (s.controls?.feedInLimit?.blocked == true) StateLine(tr("Einspeisung gesperrt"), Symbols.Lock, c.orange)
        }
    }
}

// ── Bausteine ───────────────────────────────────────────────────────────────

private fun ValueRows.row(label: String, value: String, tint: Color? = null, hint: String? = null) {
    add { ValueRow(label, value, tint = tint, hint = hint) }
}

private fun ValueRows.phases(name: String, watts: List<Double?>, signed: Boolean = false) {
    if (watts.all { it == null }) return
    watts.forEachIndexed { i, w -> row("$name L${i + 1}", if (signed) Format.signedPower(w) else Format.power(w)) }
}

private fun ValueRows.peak(d: Details, key: String) {
    d.series(key).maxByOrNull { it.value }?.let { row(tr("Spitze"), "${Format.power(it.value)} · ${Format.time(it.at)}") }
}

private fun ValueRows.prices(d: Details) {
    d.detail.spotNowCtKwh?.let { row(tr("Börsenpreis jetzt"), Format.ct(it)) }
    d.detail.importPriceNowCtKwh?.let { row(tr("Mein Bezugspreis jetzt"), Format.ct(it)) }
}

private fun todayText(kwh: Double?): String? = kwh?.let { tr("Heute %@", Format.energy(it)) }

@Composable
private fun RowsCard(title: String, modifier: Modifier = Modifier, rows: ValueRows.() -> Unit) {
    GlassCard(modifier) {
        Eyebrow(title, tint = Brand.colors.text2)
        Rows(buildList(rows))
    }
}

@Composable
private fun Hero(
    title: String, icon: ImageVector, tint: Color, value: String, caption: String?, color: Color = Brand.colors.text,
) {
    GlassCard(Modifier.semantics(mergeDescendants = true) {}, tint = tint) {
        Eyebrow(title, icon = icon, tint = tint)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(10.dp), itemVerticalAlignment = Alignment.Bottom) {
            MetricValue(value, style = MaterialTheme.typography.displaySmall, color = color)
            if (caption != null) {
                Text(caption, Modifier.padding(bottom = 6.dp), Brand.colors.text2, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

class Course(val name: String, val key: String, val color: Color, val area: Boolean = false)

fun dayDomain(date: LocalDate, zone: ZoneId): ClosedRange<Instant> =
    date.atStartOfDay(zone).toInstant()..date.plusDays(1).atStartOfDay(zone).toInstant()

/** Leistung über den heutigen Tag in kW. */
@Composable
fun PowerCourseCard(
    title: String,
    extras: PlantExtras,
    now: Instant,
    zone: ZoneId,
    tint: Color,
    series: List<Course>,
    modifier: Modifier = Modifier,
    height: Dp = 150.dp,
) {
    val today = now.atZone(zone).toLocalDate()
    val lines = series.map { s ->
        ChartLine(s.name, s.color, listOf(extras.course(s.key, today).map { ChartPoint(it.at, it.value / 1000) }), s.area)
    }
    DayChartCard(title, "kW", lines, dayDomain(today, zone), zone, modifier, tint, height)
}

@Composable
private fun ColumnScope.PowerCourseCard(title: String, d: Details, tint: Color, vararg series: Course) =
    PowerCourseCard(title, d.state.extras, d.now, d.zone, tint, series.toList())
