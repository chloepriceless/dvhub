package capital.bikinibottom.dvhub.link

import org.junit.Assert.assertEquals
import org.junit.Test

class LinkSelfTestTest {
    @Test
    fun allVectorsPass() {
        val checks = LinkSelfTest.run(Vectors.all)
        assertEquals(emptyList<String>(), checks.filter { !it.ok }.map { "${it.name}: ${it.error}" })
        // Auch die verkleinerte App muss genau so viele melden: Keine darf still wegfallen.
        assertEquals(18, checks.size)
    }

    /** Der Selbsttest muss Fehler auch finden: Jeder einzeln verfälschte Wert lässt ihn scheitern. */
    @Test
    fun selfTestNoticesWrongVectors() {
        val values = listOf(
            "keys" to "boxId", "framed" to "framedHex", "framed" to "transcriptHex", "aead" to "sealedHex",
            "relayAuth" to "deviceSig", "ticket" to "sig", "pairToken" to "token", "pairToken" to "tokenHash",
            "deviceHandshake" to "transcriptHex", "pairHandshake" to "transcriptHex", "pairHandshake" to "code",
            "pairHandshake" to "p3d", "mailbox" to "d", "qrExampleParsed" to "secret",
        )
        val unnoticed = values.filter { (area, key) ->
            val old = Vectors.all[area][key].string!!
            val wrong = old.replaceRange(4, 5, if (old[4] == '1') "2" else "1")
            val changed = json(Vectors.all.obj!! + (area to json(Vectors.all[area].obj!! + (key to json(wrong)))))
            LinkSelfTest.run(changed).all { it.ok }
        }
        assertEquals(emptyList<Pair<String, String>>(), unnoticed)
    }
}
