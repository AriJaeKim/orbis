"""OBP/1 shared Rust/JVM wire vectors. Pure smoke requires no Cargo, Android SDK or device."""
import hashlib
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
import zlib

from test_phone_meter_wire import NO_WINDOW, jdk

ROOT = Path(__file__).resolve().parents[1]
JAVA = ROOT / "android/fw-app/src/com/fleetwatch/app/transport"
RUST = ROOT / "rust/crates/fw-contract/src/obp"
JDK = jdk()


def vectors():
    # The Rust tests consume exactly this same data block.
    source = (RUST / "tests.rs").read_text(encoding="utf-8")
    block = source.split('const GOLDEN: &str = r#"', 1)[1].split('"#;', 1)[0]
    return dict(line.split() for line in block.strip().splitlines())


def oversized_frame(generation):
    stream = zlib.compressobj(wbits=-15)
    body = generation + stream.compress(bytes(262_145)) + stream.flush()
    assert 128 <= len(body) < 16384
    return bytes((0x92, 128 | (len(body) & 127), len(body) >> 7)) + body


class DictionaryTest(unittest.TestCase):
    def test_generation_and_dictionary_back_reference(self):
        source = (RUST / "dict.rs").read_text(encoding="utf-8")
        seed_block = source.split("const SEED:", 1)[1].split(".as_bytes();", 1)[0]
        seed = "".join(re.findall('r#"(.*?)"#', seed_block)).encode("ascii")
        self.assertTrue(seed)
        dictionary = (seed * (16384 // len(seed) + 1))[:16384]
        frame = bytes.fromhex(vectors()["delta"])
        self.assertEqual(hashlib.sha256(dictionary).digest(), frame[2:34])
        with self.assertRaises(zlib.error):
            zlib.decompress(frame[34:], -15)
        inflater = zlib.decompressobj(-15, zdict=dictionary)
        self.assertEqual(inflater.decompress(frame[34:]), b'{"thread_id":"t7","tokens":321,"quota_remaining":42}')
        self.assertTrue(inflater.eof)


HARNESS = r"""
package com.fleetwatch.app.transport;

import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import static com.fleetwatch.app.transport.ObpFrame.*;
import static com.fleetwatch.app.transport.ObpScalarTick.*;

public final class Golden {
    static byte[] hex(String s) {
        byte[] bytes = new byte[s.length()/2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(s.substring(2*i, 2*i+2), 16);
        }
        return bytes;
    }

    static void same(byte[] expected, byte[] actual) {
        if (!Arrays.equals(expected, actual)) throw new AssertionError(Arrays.toString(actual));
    }

    static void reject(String reason, Runnable call) {
        try {
            call.run();
        } catch (IllegalArgumentException e) {
            if (reason.equals(e.getMessage())) return;
            throw e;
        }
        throw new AssertionError("Accepted " + reason);
    }

    static void frames(byte[] ping, byte[] nonce, byte[] hello) {
        same(ping, encode(PING, CODEC_RAW, CONTROL, new byte[0]));
        same(nonce, encode(PING, CODEC_RAW, CONTROL, hex("1234")));
        same(hex("1234"), decode(nonce).payload);
        reject("InvalidLength", () -> decode(hex("2003000000")));
        Hello h = Hello.decode(hello);
        assert h.version == 1 && h.epoch == 7 && h.cursor == 300 && h.capabilitiesMask == 5;
        for (int i = 0; i < 32; i++) assert h.schemaHash[i] == i && h.bundleHash[i] == i + 32;
        same(hello, h.encode());
        Hello high = new Hello(1, -1L, Long.MIN_VALUE, h.schemaHash, h.bundleHash, -1L);
        Hello decoded = Hello.decode(high.encode());
        assert decoded.epoch == -1L && decoded.cursor == Long.MIN_VALUE && decoded.capabilitiesMask == -1L;
        hello[2] = 2;
        reject("InvalidHello", () -> Hello.decode(hello));
        reject("InvalidHello", () -> Hello.decode(hex("0003010000")));
        for (String bad : new String[]{"8080", "808000", "80ffffffffffffffffff02", "8080808080808080808080"}) {
            reject("InvalidVarint", () -> decode(hex(bad)));
        }
        reject("FrameTooLarge", () -> decode(hex("80ffffffffffffffffff01")));
        reject("InvalidLength", () -> decode(hex("80010000")));
        reject("InvalidHeader", () -> decode(hex("9800")));
        for (int kind : new int[]{ENTITY_DELTA, SNAPSHOT, COMMAND, RECEIPT, ERROR}) {
            ObpFrame f = decode(encode(kind, CODEC_RAW, ENTITIES, nonce));
            assert f.kind == kind && f.domain == ENTITIES && f.codec == CODEC_RAW;
            same(nonce, f.payload);
        }
    }

    static void ticks(byte[] tick, byte[] max) {
        ObpScalarTick prev = new ObpScalarTick(0, 100, 60, 0, 0, 0);
        ObpScalarTick next = decodeDelta(prev, tick);
        assert next.tokens == 150 && next.quotaRemaining == 58 && next.resetSeconds == 59
            && next.pacePerMinute == 3 && next.queued == 0 && next.active == 1;
        same(tick, encodeDelta(prev, next));
        assert encodeDelta(prev, prev).length == 0;
        int a = Integer.MIN_VALUE, b = Integer.MAX_VALUE;
        ObpScalarTick lo = new ObpScalarTick(a, a, a, a, a, 0);
        ObpScalarTick hi = new ObpScalarTick(b, b, b, b, b, 65535);
        same(max, encodeDelta(lo, hi));
        assert encodeDelta(decodeDelta(lo, max), hi).length == 0;
        assert encodeDelta(decodeDelta(hi, encodeDelta(hi, lo)), lo).length == 0;
        reject("InvalidTick", () -> decodeDelta(hi, max));
        for (String bad : new String[]{"490100", "490140", "49020100", "49022001", "4903010202"}) {
            reject("InvalidTick", () -> decodeDelta(prev, hex(bad)));
        }
        reject("InvalidVarint", () -> decodeDelta(prev, hex("49020180")));
    }

    static void sensitive(byte[] compressed) {
        String reason = "CompressionForbiddenForSensitiveDomain";
        for (int domain : new int[]{APPROVALS, SECRETS, ESTOP}) {
            byte[] raw = hex("cafe");
            same(raw, decode(encode(COMMAND, CODEC_RAW, domain, raw)).payload);
            compressed[0] = (byte) ((compressed[0] & ~7) | domain);
            reject(reason, () -> decode(compressed));
            for (int codec : new int[]{CODEC_SCALAR_BITMASK, CODEC_DEFLATE_DICT, 3}) {
                reject(reason, () -> encode(COMMAND, codec, domain, raw));
                byte header = (byte) (COMMAND << 5 | codec << 3 | domain);
                reject(reason, () -> decode(new byte[]{header}));
            }
        }
    }

    static void dictionary(byte[] delta, byte[] oversized) {
        byte[] data = "{\"thread_id\":\"t7\",\"tokens\":321,\"quota_remaining\":42}"
            .getBytes(StandardCharsets.US_ASCII);
        same(data, decode(delta).payload);
        same(delta, encode(ENTITY_DELTA, CODEC_DEFLATE_DICT, ENTITIES, data));
        for (int codec : new int[]{CODEC_RAW, CODEC_DEFLATE_DICT}) {
            for (int size : new int[]{0, MAX_OBP_FRAME_BYTES}) {
                byte[] payload = new byte[size];
                same(payload, decode(encode(SNAPSHOT, codec, ENTITIES, payload)).payload);
            }
            reject("FrameTooLarge", () -> encode(SNAPSHOT, codec, ENTITIES, new byte[MAX_OBP_FRAME_BYTES+1]));
        }
        reject("FrameTooLarge", () -> decode(oversized));
        byte[] noise = new byte[MAX_OBP_FRAME_BYTES];
        new java.util.Random(1).nextBytes(noise);
        reject("FrameTooLarge", () -> encode(SNAPSHOT, CODEC_DEFLATE_DICT, ENTITIES, noise));
        byte[] smaller = Arrays.copyOf(noise, 64000);
        same(smaller, decode(encode(SNAPSHOT, CODEC_DEFLATE_DICT, ENTITIES, smaller)).payload);
        byte[] shortBody = Arrays.copyOf(delta, delta.length-1);
        shortBody[1]--;
        reject("InvalidDeflate", () -> decode(shortBody));
        byte[] extra = Arrays.copyOf(delta, delta.length+1);
        extra[1]++;
        reject("InvalidDeflate", () -> decode(extra));
        delta[2] ^= 1;
        reject("DictionaryMismatch", () -> decode(delta));
    }

    public static void main(String[] args) {
        switch (args[0]) {
            case "frames": frames(hex(args[1]), hex(args[2]), hex(args[3])); break;
            case "ticks": ticks(hex(args[1]), hex(args[2])); break;
            case "sensitive": sensitive(hex(args[1])); break;
            case "dictionary": dictionary(hex(args[1]), hex(args[2])); break;
            default: throw new AssertionError();
        }
    }
}
"""


@unittest.skipIf(JDK is None, "JDK unavailable for OBP/1 JVM parity")
class JavaGoldenTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compiler, cls.java = JDK
        folder = tempfile.TemporaryDirectory(prefix="obp-")
        cls.addClassCleanup(folder.cleanup)
        cls.classes = folder.name
        harness = Path(folder.name) / "Golden.java"
        harness.write_text(HARNESS, encoding="utf-8")
        sources = [JAVA / f"Obp{name}.java" for name in ("Frame", "ScalarTick", "DictCodec")]
        result = subprocess.run(
            [compiler, "--release", "11", "-encoding", "UTF-8", "-Xlint:all", "-Werror",
             "-d", folder.name, *sources, harness],
            capture_output=True, text=True, timeout=60, creationflags=NO_WINDOW)
        if result.returncode:
            raise AssertionError(result.stdout + result.stderr)
        cls.golden = vectors()

    def verify(self, *args):
        result = subprocess.run(
            [self.java, "-ea", "-cp", self.classes, "com.fleetwatch.app.transport.Golden", *args],
            capture_output=True, text=True, timeout=30, creationflags=NO_WINDOW)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_header_ping_hello_and_varints(self):
        self.verify("frames", self.golden["ping"], self.golden["ping_nonce"], self.golden["hello"])

    def test_tick_deltas_and_extremes(self):
        self.verify("ticks", self.golden["tick"], self.golden["max"])

    def test_sensitive_domains(self):
        self.verify("sensitive", self.golden["delta"])

    def test_dictionary_and_expansion_bound(self):
        delta = self.golden["delta"]
        self.verify("dictionary", delta, oversized_frame(bytes.fromhex(delta)[2:34]).hex())
