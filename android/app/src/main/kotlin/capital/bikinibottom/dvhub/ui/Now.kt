package capital.bikinibottom.dvhub.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.State
import androidx.compose.runtime.produceState
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.repeatOnLifecycle
import capital.bikinibottom.dvhub.core.SystemController
import kotlinx.coroutines.delay
import java.time.Instant
import java.time.ZoneId

/** Jetzt, neu zu jeder vollen Minute und beim Zurückkommen in die App. */
@Composable
fun rememberNow(): State<Instant> {
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    return produceState(Instant.now()) {
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                value = Instant.now()
                delay(60_000 - System.currentTimeMillis() % 60_000)
            }
        }
    }
}

/** Hält EOS-Plan, E-Auto, Energie und Verlauf aktuell, solange die Seite offen und verbunden ist. */
@Composable
fun KeepExtras(controller: SystemController, online: Boolean) {
    LaunchedEffect(controller, online) {
        while (online) {
            controller.refreshExtras(ZoneId.systemDefault(), energy = false)
            delay(60_000)
        }
    }
    // Für sich: Rechnet die Anlage lange an der Historie, läuft alles andere weiter.
    LaunchedEffect(controller, online) {
        while (online) {
            controller.refreshEnergy()
            delay(60_000)
        }
    }
}
