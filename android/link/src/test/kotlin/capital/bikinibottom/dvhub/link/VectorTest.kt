// VectorTest.kt: bit-genau gegen dvhub/test/fixtures/mobile-link-vectors.json (Referenz Node).

package capital.bikinibottom.dvhub.link

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class VectorTest {
    private val v = Vectors.all

    private fun handshake(boxPub: ByteArray = Vectors.boxPub) =
        DeviceHandshake(boxPub, Vectors.dev(), Vectors.b64(v["deviceHandshake"]["ephDeviceSeed"]), bytes(16, 3))

    private fun pairing(secret: ByteArray = Vectors.b64(v["pairHandshake"]["secret"])) = PairHandshake(
        Vectors.boxPub, secret, Vectors.dev(), Vectors.b64(v["pairHandshake"]["ephDeviceSeed"]), bytes(16, 7),
    )

    @Test
    fun base64UrlIsStrict() {
        assertArrayEquals(byteArrayOf(1, 2, 3), Base64Url.decode("AQID"))
        assertEquals("-_8", Base64Url.encode(byteArrayOf(0xfb.toByte(), 0xff.toByte())))
        // Füllzeichen, falsches Alphabet, unmögliche Länge, Restbits, Leerraum
        for (bad in listOf("AQID=", "AQ+D", "A", "AR", "AQ ID", "AQID\n", "AQÏD")) {
            assertFails<LinkException.BadBase64Url> { Base64Url.decode(bad) }
        }
        assertFails<LinkException.BadLength> { Base64Url.decode("AQID", 4) }
    }

    @Test
    fun keysAndIds() {
        assertEquals(v["keys"]["boxId"].string, Vectors.box().id)
        assertEquals(v["keys"]["devId"].string, Vectors.dev().id)
        assertEquals(v["keys"]["devPub"].string, Base64Url.encode(Vectors.dev().publicRaw))
    }

    @Test
    fun framedAndTranscript() {
        val parts = arrayOf<Any>("abc", "", "Grüße", 1_792_674_389L)
        assertEquals(v["framed"]["framedHex"].string, framed(*parts).hex())
        assertEquals(v["framed"]["transcriptHex"].string, transcript(*parts).hex())
        assertEquals(2 + 0xFFFF, framed(ByteArray(0xFFFF)).size)
        assertFails<LinkException.FieldTooLong> { framed(ByteArray(0x10000)) }
    }

    @Test
    fun relayAuth() {
        val ra = v["relayAuth"]
        val box = relayAuthData("box", ra["challenge"].string!!)
        val dev = relayAuthData("device", ra["challenge"].string!!)
        assertEquals(ra["boxDataHex"].string, box.hex())
        assertEquals(ra["deviceDataHex"].string, dev.hex())
        assertTrue(verifySignature(Vectors.boxPub, box, Vectors.b64(ra["boxSig"])))
        assertTrue(verifySignature(Vectors.devPub, dev, Vectors.b64(ra["deviceSig"])))
        assertFalse(verifySignature(Vectors.devPub, box, Vectors.b64(ra["deviceSig"])))
        assertTrue(verifySignature(Vectors.devPub, dev, Vectors.dev().sign(dev)))
    }

    @Test
    fun signaturesAlwaysHave64RawBytes() {
        val signer = Vectors.dev()
        // r und s haben je nach Signatur führende Nullen; roh bleiben es immer 64 Byte.
        repeat(300) { i ->
            val data = "Nachricht $i".toByteArray()
            val sig = signer.sign(data)
            assertEquals(64, sig.size)
            assertTrue(verifySignature(signer.publicRaw, data, sig))
        }
    }

    @Test
    fun invalidSignaturesAndKeysAreRejected() {
        val data = "x".toByteArray()
        val sig = Vectors.dev().sign(data)
        for (i in listOf(0, 31, 32, 63)) {
            val bad = sig.copyOf().also { it[i] = (it[i].toInt() xor 1).toByte() }
            assertFalse(verifySignature(Vectors.devPub, data, bad))
        }
        assertFalse(verifySignature(Vectors.devPub, data, ByteArray(64)))
        assertFalse(verifySignature(Vectors.devPub, data, bytes(64, 0xff)))
        assertFalse(verifySignature(Vectors.devPub, data, sig.copyOf(63)))
        // Punkt liegt nicht auf der Kurve; falsche Form; falsche Länge
        val off = Vectors.devPub.also { it[64] = (it[64].toInt() xor 1).toByte() }
        assertFails<LinkException.BadPublicKey> { P256.publicKey(off) }
        assertFalse(verifySignature(off, data, sig))
        assertFails<LinkException.BadPublicKey> { P256.publicKey(byteArrayOf(4) + ByteArray(64)) }
        assertFails<LinkException.BadPublicKey> { P256.publicKey(Vectors.devPub.also { it[0] = 2 }) }
        assertFails<LinkException.BadPublicKey> { P256.publicKey(ByteArray(0)) }
    }

    @Test
    fun ticketChecksSignatureAndExpiry() {
        val t = v["ticket"]!!
        assertEquals(
            VerifiedTicket(v["keys"]["boxId"].string!!, v["keys"]["devId"].string!!),
            verifyTicket(t, 1_800_000_000),
        )
        // Zeitversatz: bis eine Sekunde vor Ablauf gültig, genau bei Ablauf nicht mehr (wie Node).
        assertNotNull(verifyTicket(t, 4_102_444_799))
        assertNull(verifyTicket(t, 4_102_444_800))
        assertNull(verifyTicket(json(t.obj!! + ("dev" to json("AAAAAAAAAAAAAAAAAAAAAA"))), 1_800_000_000))
        assertNull(verifyTicket(json(t.obj!! + ("exp" to json(4_102_444_801))), 1_800_000_000))
        assertNull(verifyTicket(json(t.obj!! + ("v" to json(2))), 1_800_000_000))
        assertNull(verifyTicket(null, 1_800_000_000))
        // `exp` bleibt beim Lesen und Schreiben eine ganze Zahl, sonst passt die Signatur nicht.
        assertTrue(decodeJson(t.encoded()).encoded().contains("\"exp\":4102444800"))
    }

    @Test
    fun pairToken() {
        val token = pairRelayToken(Vectors.b64(v["pairToken"]["secret"]))
        assertEquals(v["pairToken"]["token"].string, Base64Url.encode(token))
        assertEquals(v["pairToken"]["tokenHash"].string, pairTokenHash(token))
    }

    @Test
    fun deviceHandshakeMatchesNode() {
        val h = v["deviceHandshake"]
        val hs = handshake()
        assertEquals(h["hs1"], hs.hello())
        val r = hs.onHs2(h["hs2"]!!)
        assertEquals(h["transcriptHex"].string, r.transcript.hex())
        val client = transcript(r.transcript, "client")
        assertTrue(verifySignature(Vectors.devPub, client, Vectors.b64(h["hs3"]["sig"])))
        assertTrue(verifySignature(Vectors.devPub, client, Vectors.b64(r.hs3["sig"])))
        for (item in h["deviceToBox"].array!!) {
            assertEquals(item["d"].string, r.session.sealBytes(item["plaintext"].string!!.toByteArray()))
        }
        for (item in h["boxToDevice"].array!!) {
            assertEquals(item["plaintext"].string, r.session.openBytes(item["d"].string!!).toString(Charsets.UTF_8))
        }
        // Wiederholung: dieselbe Nachricht ein zweites Mal passt nicht mehr zum Zähler.
        assertFails<LinkException.DecryptFailed> { r.session.openBytes(h["boxToDevice"].array!!.first()["d"].string!!) }
        // Ein Handshake gilt nur einmal.
        assertFails<LinkException.Handshake> { hs.onHs2(h["hs2"]!!) }
    }

    @Test
    fun handshakeRejectsForeignBoxAndManipulation() {
        val hs2 = v["deviceHandshake"]["hs2"]!!
        assertFails<LinkException.BoxSignatureInvalid> { handshake(SoftwareSigner.generate().publicRaw).onHs2(hs2) }
        // Jedes veränderte Feld macht das Transkript und damit die Signatur ungültig.
        for (field in listOf("e", "n", "sig")) {
            val changed = Vectors.b64(hs2[field]).also { it[5] = (it[5].toInt() xor 1).toByte() }
            assertFails<LinkException.BoxSignatureInvalid> {
                handshake().onHs2(json(hs2.obj!! + (field to json(Base64Url.encode(changed)))))
            }
            assertFails<LinkException> { handshake().onHs2(json(hs2.obj!! - field)) }
        }
        assertFails<LinkException.Handshake> { handshake().onHs2(json(hs2.obj!! + ("t" to json("p2")))) }
    }

    @Test
    fun sessionDetectsReorderedMissingAndChangedFrames() {
        fun session() = handshake().onHs2(v["deviceHandshake"]["hs2"]!!).session
        // Vertauscht oder ausgelassen: zwei echte Node-Rahmen Gerät → Box, gelesen mit dem Schlüssel der Box.
        val (one, two) = v["deviceHandshake"]["deviceToBox"].array!!.map { it["d"].string!! }
        val box = session().mirrored()
        assertFails<LinkException.DecryptFailed> { box.openBytes(two) }
        box.openBytes(one)
        box.openBytes(two)
        val first = v["deviceHandshake"]["boxToDevice"].array!!.single()["d"].string!!
        // Verändert: jedes Byte zählt, auch im Tag
        val raw = Base64Url.decode(first)
        for (i in listOf(0, raw.size / 2, raw.size - 1)) {
            val bad = raw.copyOf().also { it[i] = (it[i].toInt() xor 1).toByte() }
            assertFails<LinkException.DecryptFailed> { session().openBytes(Base64Url.encode(bad)) }
        }
        assertFails<LinkException.DecryptFailed> { session().openBytes(Base64Url.encode(raw.copyOf(15))) }
        // Eigene Rahmen lassen sich nicht zurückspiegeln (je Richtung ein eigener Schlüssel).
        val s = session()
        assertFails<LinkException.DecryptFailed> { s.openBytes(s.sealBytes("{}".toByteArray())) }
        // Andere Sitzung, andere Schlüssel
        val other = DeviceHandshake(Vectors.boxPub, Vectors.dev())
        assertNotEquals(other.hello(), DeviceHandshake(Vectors.boxPub, Vectors.dev()).hello())
    }

    @Test
    fun destroyedSessionNeverEncryptsWithClearedKeys() {
        val session = handshake().onHs2(v["deviceHandshake"]["hs2"]!!).session
        val frame = v["deviceHandshake"]["boxToDevice"].array!!.single()["d"].string!!
        session.destroy()
        assertFails<LinkException.Handshake> { session.sealBytes("{}".toByteArray()) }
        assertFails<LinkException.Handshake> { session.openBytes(frame) }
        val shared = bytes(32, 5)
        SessionKeys(shared, ByteArray(32), "test")
        assertArrayEquals("Gemeinsames Geheimnis überschrieben", ByteArray(32), shared)
        val payload = PairPayload.parse(v["qrExample"].string!!)
        payload.destroy()
        assertArrayEquals(ByteArray(32), payload.secret)
    }

    @Test
    fun pairHandshakeMatchesNode() {
        val h = v["pairHandshake"]
        val hs = pairing()
        assertEquals(h["p1"], hs.hello())
        val r = hs.onP2(h["p2"]!!, "Chrissis iPhone", "iPhone Duo")
        assertEquals(h["transcriptHex"].string, r.transcript.hex())
        assertEquals(h["code"].string, r.code)
        val p3 = r.session.mirrored().open(h["p3d"].string!!)
        assertEquals(v["keys"]["devPub"], p3["pub"])
        assertEquals("Chrissis iPhone", p3["name"].string)
        val client = transcript(r.transcript, "pair-client")
        assertTrue(verifySignature(Vectors.devPub, client, Vectors.b64(p3["sig"])))
        assertTrue(verifySignature(Vectors.devPub, client, Vectors.b64(r.p3["sig"])))
        val wait = h["boxToDevice"].array!!.first()
        assertEquals(wait["plaintext"].string, r.session.openBytes(wait["d"].string!!).toString(Charsets.UTF_8))
    }

    @Test
    fun wrongQrSecretCannotDecrypt() {
        val h = v["pairHandshake"]
        val r = pairing(bytes(32, 1)).onP2(h["p2"]!!, "x", "y")
        assertFails<LinkException.DecryptFailed> { r.session.openBytes(h["boxToDevice"].array!!.first()["d"].string!!) }
    }

    @Test
    fun smallOrderPointsAreRejected() {
        val one = ByteArray(32).also { it[0] = 1 }
        for (point in listOf(ByteArray(32), one)) {
            assertFails<LinkException.BadEphemeral> { Ephemeral(bytes(32, 1)).shared(point) }
        }
        assertFails<LinkException.BadEphemeral> { Ephemeral().shared(ByteArray(31)) }
    }

    @Test
    fun mailbox() {
        val m = v["mailbox"]
        val key = Vectors.b64(m["key"])
        val dev = m["devId"].string!!
        val d = m["d"].string!!
        assertEquals(decodeJson(m["plaintext"].string!!), openMailbox(key, dev, d))
        assertFails<LinkException.DecryptFailed> { openMailbox(key, "anderesGeraet", d) }
        assertFails<LinkException.DecryptFailed> { openMailbox(bytes(32, 8), dev, d) }
        assertFails<LinkException.DecryptFailed> { openMailbox(key, dev, Base64Url.encode(ByteArray(27))) }
    }

    @Test
    fun rawAead() {
        val a = v["aead"]
        val sealed = aeadSeal(
            Vectors.b64(a["key"]), a["nonceHex"].string!!.unhex(),
            a["plaintext"].string!!.toByteArray(), a["aadHex"].string!!.unhex(),
        )
        assertEquals(a["sealedHex"].string, sealed.hex())
    }

    @Test
    fun counterIsBigEndianInTheLastEightBytes() {
        assertEquals("000000000102030405060708", counterNonce(0x0102030405060708).hex())
    }

    @Test
    fun qrExample() {
        val e = v["qrExampleParsed"]
        val p = PairPayload.parse("  ${v["qrExample"].string}\n")
        assertEquals(e["box"].string, Base64Url.encode(p.boxPublicRaw))
        assertEquals(e["secret"].string, Base64Url.encode(p.secret))
        assertEquals("DVhub Test", p.name)
        assertEquals(e["lan"].array!!.map { it.string }, p.lan)
        assertEquals(e["relay"].string, p.relay)
        assertEquals(e["exp"].long, p.expires.epochSecond)
        assertFalse("Geheimnis in toString", p.toString().contains(e["secret"].string!!))

        assertFails<LinkException.NotAPairingCode> { PairPayload.parse("https://example.org") }
        assertFails<LinkException.VersionUnsupported> { PairPayload.parse("dvhub://pair?v=2&b=x&s=y") }
        val base = "dvhub://pair?v=1&b=${e["box"].string}&s=${e["secret"].string}"
        val minimal = PairPayload.parse("$base&e=1&n=X")
        assertTrue(minimal.lan.isEmpty())
        assertNull(minimal.relay)
        val odd = PairPayload.parse("$base&e=99999999999999999&l=a%2Fb%2Cok.local&r=http%3A%2F%2Fx&n=100%&n=zweiter")
        assertEquals(listOf("ws://ok.local/api/mobile-link/ws"), odd.lan)
        assertNull(odd.relay)
        assertEquals("100%", odd.name)
    }
}
