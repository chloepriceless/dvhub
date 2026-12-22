// Navigation.kt: Bereiche der App und der Weg zurück.

package capital.bikinibottom.dvhub.ui

import androidx.compose.ui.graphics.vector.ImageVector
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.ui.design.Symbols

enum class Area(val icon: ImageVector, val kind: Kind) {
    DASHBOARD(Symbols.Dashboard, Kind.TAB),
    PLAN(Symbols.Plan, Kind.TAB),
    HISTORY(Symbols.History, Kind.TAB),
    MARKET(Symbols.Market, Kind.TAB),
    NEWS(Symbols.News, Kind.TAB),
    MORE(Symbols.More, Kind.PAGE),
    CONTROL(Symbols.Stop, Kind.MORE),
    INTEGRATIONS(Symbols.Plug, Kind.MORE),
    SYSTEM(Symbols.System, Kind.MORE),
    SYSTEMS(Symbols.Plants, Kind.MORE),
    APPEARANCE(Symbols.Palette, Kind.MORE),
    ABOUT(Symbols.Info, Kind.MORE),
    PAIR(Symbols.Camera, Kind.PAGE),
    ARTICLE(Symbols.News, Kind.PAGE),
    EV(Symbols.Car, Kind.PAGE),
    PV(Symbols.Solar, Kind.DETAIL),
    BATTERY(Symbols.Battery, Kind.DETAIL),
    GRID(Symbols.Grid, Kind.DETAIL),
    HOME(Symbols.Home, Kind.DETAIL),
    MONEY(Symbols.Euro, Kind.DETAIL),
    STATE(Symbols.Info, Kind.DETAIL);

    enum class Kind {
        /** Reiter unten, breit oben in der Leiste. */
        TAB,

        /** Steht unter „Mehr“, breit direkt in der Leiste. */
        MORE,

        /** Detailwerte hinter dem Überblick. */
        DETAIL,
        PAGE,
    }

    val title: String
        get() = when (this) {
            DASHBOARD -> tr("Überblick")
            PLAN -> tr("Plan")
            HISTORY -> tr("Historie")
            MARKET -> tr("Markt")
            NEWS, ARTICLE -> tr("Nachrichten")
            MORE -> tr("Mehr")
            CONTROL -> tr("Steuern")
            INTEGRATIONS -> tr("Integrationen")
            SYSTEM -> tr("System")
            SYSTEMS -> tr("Anlagen")
            APPEARANCE -> tr("Darstellung")
            ABOUT -> tr("Über")
            PAIR -> tr("Anlage koppeln")
            EV -> tr("E-Auto")
            PV -> tr("PV")
            BATTERY -> tr("Akku")
            GRID -> tr("Netz")
            HOME -> tr("Haus")
            MONEY -> tr("Heute")
            STATE -> tr("Zustand")
        }

    companion object {
        val tabs = entries.filter { it.kind == Kind.TAB }

        /** „Steuern“ nur mit dem Recht dazu. */
        fun more(canControl: Boolean) = entries.filter { it.kind == Kind.MORE && (it != CONTROL || canControl) }
    }
}

/** Offene Seiten, die letzte ist zu sehen. Ganz unten liegt immer der Überblick. */
data class Trail(val areas: List<Area> = listOf(Area.DASHBOARD)) {
    val current: Area get() = areas.last()
    val canGoBack: Boolean get() = areas.size > 1

    /** Ein Reiter beginnt neu, alles andere kommt obendrauf. */
    fun open(area: Area): Trail = when (area) {
        in areas -> Trail(areas.take(areas.indexOf(area) + 1))
        in Area.tabs -> Trail(listOf(Area.DASHBOARD, area))
        else -> Trail(areas + area)
    }

    /** Aus der Leiste gewählt: kein Umweg über frühere Seiten. */
    fun jump(area: Area): Trail = Trail(listOf(Area.DASHBOARD, area).distinct())

    fun back(): Trail = if (canGoBack) Trail(areas.dropLast(1)) else this

    /** Der hervorgehobene Eintrag der Leiste. */
    fun highlighted(shown: List<Area>): Area = areas.last { it in shown }
}
