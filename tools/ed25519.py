"""Pure-Python Ed25519 (RFC 8032) signing and verification for Fleet Watch's signed updates.

Standard library only (hashlib, os), Python 3.9+, any OS. Nothing here is constant-time: it is meant for
verifying the package owner's update signatures on the user's machine and for signing releases on the owner's,
not for a server that signs attacker-chosen data under timing observation.

  python -I ed25519.py            run the RFC 8032 section 7.1 self-test and print the time of one verify
  python -I ed25519.py keygen     print a fresh private seed and its public key (hex); tools/release.py wraps this

API (bytes in, bytes out; hex helpers at the bottom):
  seed = generate_seed()              32 random bytes, the private key
  pub = public_key(seed)              32 bytes
  sig = sign(seed, message)           64 bytes
  verify(pub, message, sig) -> bool   never raises on bad input, just returns False
  selftest() -> float                 seconds for one verify; raises AssertionError when a vector fails
"""
import hashlib
import os
import sys
import time

__all__ = ['generate_seed', 'public_key', 'sign', 'verify', 'selftest', 'to_hex', 'from_hex',
           'SEED_LEN', 'PUBLIC_KEY_LEN', 'SIGNATURE_LEN']

SEED_LEN = 32
PUBLIC_KEY_LEN = 32
SIGNATURE_LEN = 64

# Curve constants (RFC 8032 section 5.1).
_P = 2 ** 255 - 19
_Q = 2 ** 252 + 27742317777372353535851937790883648493
_D = (-121665 * pow(121666, _P - 2, _P)) % _P
_SQRT_M1 = pow(2, (_P - 1) // 4, _P)
_2D = (2 * _D) % _P


def _inv(x):
    return pow(x, _P - 2, _P)


# Points are extended twisted Edwards coordinates (X, Y, Z, T): x = X/Z, y = Y/Z, x*y = T/Z.
def _point_add(a, b):
    x1, y1, z1, t1 = a
    x2, y2, z2, t2 = b
    aa = (y1 - x1) * (y2 - x2) % _P
    bb = (y1 + x1) * (y2 + x2) % _P
    cc = t1 * _2D % _P * t2 % _P
    dd = z1 * 2 * z2 % _P
    e = bb - aa
    f = dd - cc
    g = dd + cc
    h = bb + aa
    return (e * f % _P, g * h % _P, f * g % _P, e * h % _P)


def _point_double(a):
    x1, y1, z1, _ = a
    aa = x1 * x1 % _P
    bb = y1 * y1 % _P
    cc = 2 * z1 * z1 % _P
    h = aa + bb
    e = h - (x1 + y1) * (x1 + y1)
    g = aa - bb
    f = cc + g
    return (e * f % _P, g * h % _P, f * g % _P, e * h % _P)


def _scalar_mult(k, point):
    """k * point by left-to-right double-and-add."""
    result = (0, 1, 1, 0)  # the neutral element
    for bit in bin(k)[2:]:
        result = _point_double(result)
        if bit == '1':
            result = _point_add(result, point)
    return result


def _compress(point):
    x, y, z, _ = point
    zi = _inv(z)
    x = x * zi % _P
    y = y * zi % _P
    return (y | ((x & 1) << 255)).to_bytes(32, 'little')


def _decompress(data):
    """The point encoded by 32 bytes, or None when the encoding is not a valid curve point (RFC 8032 5.1.3)."""
    if len(data) != 32:
        return None
    y = int.from_bytes(data, 'little')
    sign = y >> 255
    y &= (1 << 255) - 1
    if y >= _P:
        return None
    y2 = y * y % _P
    x2 = (y2 - 1) * _inv(_D * y2 + 1) % _P
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P != 0:
        x = x * _SQRT_M1 % _P
    if (x * x - x2) % _P != 0:
        return None
    if x == 0 and sign == 1:
        return None
    if (x & 1) != sign:
        x = _P - x
    return (x, y, 1, x * y % _P)


_BY = 4 * _inv(5) % _P
_BX = _decompress((_BY | (0 << 255)).to_bytes(32, 'little'))[0]
_B = (_BX, _BY, 1, _BX * _BY % _P)


def _sha512_int(*parts):
    h = hashlib.sha512()
    for part in parts:
        h.update(part)
    return int.from_bytes(h.digest(), 'little')


def _expand(seed):
    """(scalar a, prefix) from the 32-byte seed (RFC 8032 5.1.5)."""
    if not isinstance(seed, (bytes, bytearray)) or len(seed) != SEED_LEN:
        raise ValueError('an Ed25519 seed is exactly %d bytes' % SEED_LEN)
    h = hashlib.sha512(bytes(seed)).digest()
    a = int.from_bytes(h[:32], 'little')
    a &= (1 << 254) - 8
    a |= 1 << 254
    return a, h[32:]


def generate_seed():
    return os.urandom(SEED_LEN)


def public_key(seed):
    a, _ = _expand(seed)
    return _compress(_scalar_mult(a, _B))


def sign(seed, message):
    a, prefix = _expand(seed)
    message = bytes(message)
    pub = _compress(_scalar_mult(a, _B))
    r = _sha512_int(prefix, message) % _Q
    r_enc = _compress(_scalar_mult(r, _B))
    k = _sha512_int(r_enc, pub, message) % _Q
    s = (r + k * a) % _Q
    return r_enc + s.to_bytes(32, 'little')


def verify(pub, message, sig):
    """True when sig is a valid Ed25519 signature of message under pub. False for anything malformed."""
    try:
        pub = bytes(pub)
        sig = bytes(sig)
        message = bytes(message)
    except (TypeError, ValueError):
        return False
    if len(pub) != PUBLIC_KEY_LEN or len(sig) != SIGNATURE_LEN:
        return False
    a_point = _decompress(pub)
    r_point = _decompress(sig[:32])
    if a_point is None or r_point is None:
        return False
    s = int.from_bytes(sig[32:], 'little')
    if s >= _Q:
        return False
    k = _sha512_int(sig[:32], pub, message) % _Q
    left = _compress(_scalar_mult(s, _B))
    right = _compress(_point_add(r_point, _scalar_mult(k, a_point)))
    return left == right


def to_hex(data):
    return bytes(data).hex()


def from_hex(text, length=None):
    """Bytes from a hex string (whitespace tolerated); ValueError when it is not hex or not `length` bytes."""
    s = ''.join(str(text).split())
    try:
        out = bytes.fromhex(s)
    except ValueError:
        raise ValueError('not a hex string')
    if length is not None and len(out) != length:
        raise ValueError('expected %d bytes of hex, got %d' % (length, len(out)))
    return out


# Test vectors copied from RFC 8032 section 7.1: (name, secret seed, public key, message, signature), all hex.
_VECTORS = [
    ('TEST 1',
     '9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60',
     'd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a',
     '',
     'e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b'),
    ('TEST 2',
     '4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb',
     '3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c',
     '72',
     '92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00'),
    ('TEST 3',
     'c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7',
     'fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025',
     'af82',
     '6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a'),
    ('TEST 1024',
     'f5e5767cf153319517630f226876b86c8160cc583bc013744c6bf255f5cc0ee5',
     '278117fc144c72340f67d0f2316e8386ceffbf2b2428c9c51fef7c597f1d426e',
     '08b8b2b733424243760fe426a4b54908632110a66c2f6591eabd3345e3e4eb98fa6e264bf09efe12ee50f8f54e9f77b1'
     'e355f6c50544e23fb1433ddf73be84d879de7c0046dc4996d9e773f4bc9efe5738829adb26c81b37c93a1b270b20329d'
     '658675fc6ea534e0810a4432826bf58c941efb65d57a338bbd2e26640f89ffbc1a858efcb8550ee3a5e1998bd177e93a'
     '7363c344fe6b199ee5d02e82d522c4feba15452f80288a821a579116ec6dad2b3b310da903401aa62100ab5d1a36553e'
     '06203b33890cc9b832f79ef80560ccb9a39ce767967ed628c6ad573cb116dbefefd75499da96bd68a8a97b928a8bbc10'
     '3b6621fcde2beca1231d206be6cd9ec7aff6f6c94fcd7204ed3455c68c83f4a41da4af2b74ef5c53f1d8ac70bdcb7ed1'
     '85ce81bd84359d44254d95629e9855a94a7c1958d1f8ada5d0532ed8a5aa3fb2d17ba70eb6248e594e1a2297acbbb39d'
     '502f1a8c6eb6f1ce22b3de1a1f40cc24554119a831a9aad6079cad88425de6bde1a9187ebb6092cf67bf2b13fd65f270'
     '88d78b7e883c8759d2c4f5c65adb7553878ad575f9fad878e80a0c9ba63bcbcc2732e69485bbc9c90bfbd62481d9089b'
     'eccf80cfe2df16a2cf65bd92dd597b0707e0917af48bbb75fed413d238f5555a7a569d80c3414a8d0859dc65a46128ba'
     'b27af87a71314f318c782b23ebfe808b82b0ce26401d2e22f04d83d1255dc51addd3b75a2b1ae0784504df543af8969b'
     'e3ea7082ff7fc9888c144da2af58429ec96031dbcad3dad9af0dcbaaaf268cb8fcffead94f3c7ca495e056a9b47acdb7'
     '51fb73e666c6c655ade8297297d07ad1ba5e43f1bca32301651339e22904cc8c42f58c30c04aafdb038dda0847dd988d'
     'cda6f3bfd15c4b4c4525004aa06eeff8ca61783aacec57fb3d1f92b0fe2fd1a85f6724517b65e614ad6808d6f6ee34df'
     'f7310fdc82aebfd904b01e1dc54b2927094b2db68d6f903b68401adebf5a7e08d78ff4ef5d63653a65040cf9bfd4aca7'
     '984a74d37145986780fc0b16ac451649de6188a7dbdf191f64b5fc5e2ab47b57f7f7276cd419c17a3ca8e1b939ae49e4'
     '88acba6b965610b5480109c8b17b80e1b7b750dfc7598d5d5011fd2dcc5600a32ef5b52a1ecc820e308aa342721aac09'
     '43bf6686b64b2579376504ccc493d97e6aed3fb0f9cd71a43dd497f01f17c0e2cb3797aa2a2f256656168e6c496afc5f'
     'b93246f6b1116398a346f1a641f3b041e989f7914f90cc2c7fff357876e506b50d334ba77c225bc307ba537152f3f161'
     '0e4eafe595f6d9d90d11faa933a15ef1369546868a7f3a45a96768d40fd9d03412c091c6315cf4fde7cb68606937380d'
     'b2eaaa707b4c4185c32eddcdd306705e4dc1ffc872eeee475a64dfac86aba41c0618983f8741c5ef68d3a101e8a3b8ca'
     'c60c905c15fc910840b94c00a0b9d0',
     '0aab4c900501b3e24d7cdf4663326a3a87df5e4843b2cbdb67cbf6e460fec350aa5371b1508f9f4528ecea23c436d94b5e8fcd4f681e30a6ac00a9704a188a03'),
    ('TEST SHA(abc)',
     '833fe62409237b9d62ec77587520911e9a759cec1d19755b7da901b96dca3d42',
     'ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf',
     'ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd'
     '454d4423643ce80e2a9ac94fa54ca49f',
     'dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b58909351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704'),
]


def selftest():
    """Check sign/public_key/verify against the RFC 8032 vectors plus a few negatives. Returns verify seconds."""
    assert len(_VECTORS) >= 3
    verify_time = 0.0
    for name, seed_h, pub_h, msg_h, sig_h in _VECTORS:
        seed, pub, msg, sig = (bytes.fromhex(x) for x in (seed_h, pub_h, msg_h, sig_h))
        assert public_key(seed) == pub, name + ': public key'
        assert sign(seed, msg) == sig, name + ': signature'
        t0 = time.perf_counter()
        ok = verify(pub, msg, sig)
        verify_time = max(verify_time, time.perf_counter() - t0)
        assert ok, name + ': verify'
        bad_msg = (msg + b'x') if not msg else bytes([msg[0] ^ 1]) + msg[1:]
        assert not verify(pub, bad_msg, sig), name + ': altered message accepted'
        assert not verify(pub, msg, sig[:-1] + bytes([sig[-1] ^ 1])), name + ': altered signature accepted'
        assert not verify(pub, msg, bytes([sig[0] ^ 1]) + sig[1:]), name + ': altered R accepted'
        other = _VECTORS[0][2] if pub_h != _VECTORS[0][2] else _VECTORS[1][2]
        assert not verify(bytes.fromhex(other), msg, sig), name + ': wrong key accepted'
    # Malformed input never raises.
    assert not verify(b'\x00' * 32, b'', b'\x00' * 64)
    assert not verify(b'', b'', b'')
    assert not verify(b'\xff' * 32, b'x', b'\xff' * 64)  # S >= q and a bad point
    # A fresh key round-trips.
    seed = generate_seed()
    pub = public_key(seed)
    assert verify(pub, b'fleet-watch', sign(seed, b'fleet-watch'))
    return verify_time


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    if argv == ['keygen']:
        seed = generate_seed()
        print('seed    ' + to_hex(seed))
        print('public  ' + to_hex(public_key(seed)))
        return 0
    if argv:
        sys.stderr.write(__doc__)
        return 2
    t = selftest()
    print('ed25519 self-test passed (%d RFC 8032 vectors); slowest verify %.3f s' % (len(_VECTORS), t))
    return 0


if __name__ == '__main__':
    sys.exit(main())
