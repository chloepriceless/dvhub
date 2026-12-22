// LinkSelfTest.kt: rechnet alle Node-Prüfwerte mit genau dem Code, der ausgeliefert wird.
//
// Die JVM-Tests prüfen nur die unverkleinerte Bibliothek. R8 kann Verschlüsselung aber still
// verändern. Die Variante `r8check` führt diesen Selbsttest deshalb in der verkleinerten App aus.
// In anderen Builds ruft ihn niemand auf, dort entfernt R8 ihn.

package capital.bikinibottom.dvhub.link

import kotlinx.serialization.json.JsonElement
import java.math.BigInteger
import java.security.KeyFactory
import java.security.spec.ECPrivateKeySpec

object LinkSelfTest {
    class Check(val name: String, val ok: Boolean, val error: String? = null)

    /** `vectors`: Inhalt von dvhub/test/fixtures/mobile-link-vectors.json. */
    fun run(vectors: JsonElement): List<Check> = Runner(vectors).run()

    private class Runner(private val v: JsonElement) {
        private val checks = ArrayList<Check>()

        private fun check(name: String, block: () -> Boolean) {
            checks += try {
                Check(name, block())
            } catch (e: Exception) {
                Check(name, false, e.javaClass.name)
            }
        }

        /** Besteht nur, wenn abgelehnt wird. */
        private fun refused(name: String, block: () -> Unit) = check(name) {
            try {
                block()
                false
            } catch (_: LinkException) {
                true
            }
        }

        private fun b64(e: JsonElement?) = Base64Url.decode(e.string!!)
        private fun hex(b: ByteArray) = b.joinToString("") { "%02x".format(it) }
        private fun fill(n: Int, value: Int) = ByteArray(n) { value.toByte() }
        private fun JsonElement?.without(key: String, value: Any) = json(obj!! + (key to json(value)))

        private val boxPub = b64(v["keys"]["boxPub"])
        private val devPub = b64(v["keys"]["devPub"])

        private fun device(): LinkSigner {
            val spec = ECPrivateKeySpec(BigInteger(1, b64(v["keys"]["devPrivateRaw"])), P256.spec)
            return SoftwareSigner(KeyFactory.getInstance("EC").generatePrivate(spec), P256.publicKey(devPub))
        }

        fun run(): List<Check> {
            basics()
            deviceHandshake()
            pairing()
            check("Briefkasten") {
                val m = v["mailbox"]
                openMailbox(b64(m["key"]), m["devId"].string!!, m["d"].string!!) == decodeJson(m["plaintext"].string!!)
            }
            refused("Briefkasten eines anderen Geräts") {
                openMailbox(b64(v["mailbox"]["key"]), "anderes", v["mailbox"]["d"].string!!)
            }
            check("QR-Code") {
                val e = v["qrExampleParsed"]
                val p = PairPayload.parse(v["qrExample"].string!!)
                p.boxPublicRaw.contentEquals(b64(e["box"])) && p.secret.contentEquals(b64(e["secret"])) &&
                    p.name == e["name"].string && p.relay == e["relay"].string &&
                    p.lan == e["lan"].array!!.map { it.string }
            }
            return checks
        }

        private fun basics() {
            check("Kennungen") {
                keyId(boxPub) == v["keys"]["boxId"].string && device().id == v["keys"]["devId"].string
            }
            check("Feldfolge und Transkript") {
                val parts = arrayOf<Any>("abc", "", "Grüße", 1_792_674_389L)
                hex(framed(*parts)) == v["framed"]["framedHex"].string &&
                    hex(transcript(*parts)) == v["framed"]["transcriptHex"].string
            }
            check("ChaCha20-Poly1305") {
                val a = v["aead"]
                val sealed = aeadSeal(
                    b64(a["key"]), ByteArray(12), a["plaintext"].string!!.toByteArray(), "aad".toByteArray(),
                )
                a["nonceHex"].string == "00".repeat(12) && a["aadHex"].string == hex("aad".toByteArray()) &&
                    hex(sealed) == a["sealedHex"].string
            }
            check("Relay-Anmeldung") {
                val ra = v["relayAuth"]
                val data = relayAuthData("device", ra["challenge"].string!!)
                hex(data) == ra["deviceDataHex"].string && verifySignature(devPub, data, b64(ra["deviceSig"])) &&
                    !verifySignature(boxPub, data, b64(ra["deviceSig"])) &&
                    verifySignature(devPub, data, device().sign(data))
            }
            check("Ticket: gültig, abgelaufen, gefälscht") {
                val t = v["ticket"]
                verifyTicket(t, 1_800_000_000) != null && verifyTicket(t, 4_102_444_800) == null &&
                    verifyTicket(t.without("exp", 4_102_444_801), 1_800_000_000) == null
            }
            check("Kopplungs-Token (HKDF)") {
                val token = pairRelayToken(b64(v["pairToken"]["secret"]))
                Base64Url.encode(token) == v["pairToken"]["token"].string &&
                    pairTokenHash(token) == v["pairToken"]["tokenHash"].string
            }
            refused("X25519: Punkt kleiner Ordnung") { Ephemeral(fill(32, 1)).shared(ByteArray(32)) }
            refused("P-256: Punkt nicht auf der Kurve") {
                P256.publicKey(devPub.copyOf().also { it[64] = (it[64].toInt() xor 1).toByte() })
            }
        }

        private fun handshake(box: ByteArray = boxPub) = DeviceHandshake(
            box, device(), b64(v["deviceHandshake"]["ephDeviceSeed"]), fill(16, 3),
        )

        private fun deviceHandshake() {
            val h = v["deviceHandshake"]
            val hs2 = h["hs2"]!!
            check("Handshake: hs1, Transkript, hs3") {
                val hs = handshake()
                val helloOk = hs.hello() == h["hs1"]
                val r = hs.onHs2(hs2)
                helloOk && hex(r.transcript) == h["transcriptHex"].string &&
                    verifySignature(devPub, transcript(r.transcript, "client"), b64(r.hs3["sig"]))
            }
            check("Sitzung: Chiffretexte wie Node") {
                val s = handshake().onHs2(hs2).session
                h["deviceToBox"].array!!.all { s.sealBytes(it["plaintext"].string!!.toByteArray()) == it["d"].string } &&
                    h["boxToDevice"].array!!.all {
                        s.openBytes(it["d"].string!!).toString(Charsets.UTF_8) == it["plaintext"].string
                    }
            }
            refused("Sitzung: Wiederholung") {
                val s = handshake().onHs2(hs2).session
                val frame = h["boxToDevice"].array!!.first()["d"].string!!
                s.openBytes(frame)
                s.openBytes(frame)
            }
            refused("Sitzung: veränderter Rahmen") {
                val raw = b64(h["boxToDevice"].array!!.first()["d"])
                raw[0] = (raw[0].toInt() xor 1).toByte()
                handshake().onHs2(hs2).session.openBytes(Base64Url.encode(raw))
            }
            refused("Handshake: fremde Box") { handshake(devPub).onHs2(hs2) }
        }

        private fun pairing() {
            val h = v["pairHandshake"]
            fun pair(secret: ByteArray) =
                PairHandshake(boxPub, secret, device(), b64(h["ephDeviceSeed"]), fill(16, 7))
            check("Kopplung: p1, Transkript, Vergleichscode, p3") {
                val hs = pair(b64(h["secret"]))
                val helloOk = hs.hello() == h["p1"]
                val r = hs.onP2(h["p2"]!!, "Name", "Modell")
                val p3 = r.session.mirrored().open(h["p3d"].string!!)
                val wait = h["boxToDevice"].array!!.first()
                helloOk && hex(r.transcript) == h["transcriptHex"].string && r.code == h["code"].string &&
                    p3["pub"] == v["keys"]["devPub"] &&
                    r.session.openBytes(wait["d"].string!!).toString(Charsets.UTF_8) == wait["plaintext"].string
            }
            refused("Kopplung: falsches Geheimnis") {
                pair(fill(32, 1)).onP2(h["p2"]!!, "x", "y").session
                    .openBytes(h["boxToDevice"].array!!.first()["d"].string!!)
            }
        }
    }
}
