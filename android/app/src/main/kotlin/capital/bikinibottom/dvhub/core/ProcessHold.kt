// ProcessHold.kt: hält die App im Hintergrund für ein paar Sekunden am Laufen.

package capital.bikinibottom.dvhub.core

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import kotlinx.coroutines.Job
import java.util.concurrent.ConcurrentLinkedQueue

/**
 * Für die Frist eines übergebenen Not-Halts (höchstens 5 s). Solange ein Empfänger läuft, behandelt
 * Android die App als aktiv und friert sie nicht ein. Im Vordergrund zugestellt darf er 10 s
 * dauern. Das braucht keine Berechtigung, anders als ein Vordergrunddienst. Nicht aufhalten lässt
 * sich, dass Android oder der Nutzer den Prozess beendet oder das Gerät schläft.
 */
class ProcessHold : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val job = waiting.poll() ?: return
        val result = goAsync()
        job.invokeOnCompletion { result.finish() }
    }

    companion object {
        private val waiting = ConcurrentLinkedQueue<Job>()

        fun until(context: Context, job: Job) {
            waiting += job
            val intent = Intent(context, ProcessHold::class.java).addFlags(Intent.FLAG_RECEIVER_FOREGROUND)
            context.sendBroadcast(intent)
        }
    }
}
