#!/usr/bin/env python3
import base64
import hashlib
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

SEED = b"raydo-fixture-debug-keystore-v1"
SMALL_PRIMES = (
    3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71,
    73, 79, 83, 89, 97, 101, 103, 107, 109, 113, 127, 131, 137, 139, 149,
    151, 157, 163, 167, 173, 179, 181, 191, 193, 197, 199, 211, 223, 227,
    229, 233, 239, 241, 251,
)
MR_BASES = (2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47)


def drbg_bytes(label, nbytes):
    out = bytearray()
    counter = 0
    while len(out) < nbytes:
        digest = hashlib.sha256(SEED + b":" + label + b":" + counter.to_bytes(4, "big")).digest()
        out.extend(digest)
        counter += 1
    return bytes(out[:nbytes])


def is_probable_prime(n):
    if n < 2:
        return False
    for p in SMALL_PRIMES:
        if n == p:
            return True
        if n % p == 0:
            return False
    d = n - 1
    s = 0
    while d % 2 == 0:
        d //= 2
        s += 1
    for a in MR_BASES:
        if a >= n:
            continue
        x = pow(a, d, n)
        if x == 1 or x == n - 1:
            continue
        for _ in range(s - 1):
            x = pow(x, 2, n)
            if x == n - 1:
                break
        else:
            return False
    return True


def deterministic_prime(label, bits):
    nbytes = (bits + 7) // 8
    raw = int.from_bytes(drbg_bytes(label, nbytes), "big")
    candidate = raw | (1 << (bits - 1)) | (1 << (bits - 2)) | 1
    while not is_probable_prime(candidate):
        candidate += 2
    return candidate


def der_len(n):
    if n < 0x80:
        return bytes([n])
    body = n.to_bytes((n.bit_length() + 7) // 8, "big")
    return bytes([0x80 | len(body)]) + body


def der_int(n):
    if n == 0:
        body = b"\x00"
    else:
        body = n.to_bytes((n.bit_length() + 7) // 8, "big")
        if body[0] & 0x80:
            body = b"\x00" + body
    return b"\x02" + der_len(len(body)) + body


def der_seq(items):
    body = b"".join(items)
    return b"\x30" + der_len(len(body)) + body


def rsa_pkcs1_pem():
    e = 65537
    p = deterministic_prime(b"prime-p", 1024)
    q = deterministic_prime(b"prime-q", 1024)
    while p == q or math.gcd(e, (p - 1) * (q - 1)) != 1:
        q += 2
        while not is_probable_prime(q):
            q += 2
    if p < q:
        p, q = q, p
    n = p * q
    phi = (p - 1) * (q - 1)
    d = pow(e, -1, phi)
    dp = d % (p - 1)
    dq = d % (q - 1)
    qi = pow(q, -1, p)
    der = der_seq([
        der_int(0),
        der_int(n),
        der_int(e),
        der_int(d),
        der_int(p),
        der_int(q),
        der_int(dp),
        der_int(dq),
        der_int(qi),
    ])
    b64 = base64.encodebytes(der).decode("ascii")
    hdr = "-" * 5 + "BEGIN " + "RSA PRIVATE KEY" + "-" * 5
    ftr = "-" * 5 + "END " + "RSA PRIVATE KEY" + "-" * 5
    return f"{hdr}\n{b64}{ftr}\n"


def generate(out_path, alias="androiddebugkey", password="android"):
    out = Path(out_path)
    out.parent.mkdir(parents=True, exist_ok=True)
    pem = rsa_pkcs1_pem()
    with tempfile.TemporaryDirectory(prefix="raydo-debug-ks-") as td:
        key_path = Path(td) / "key.pem"
        cert_path = Path(td) / "cert.pem"
        key_path.write_text(pem, encoding="ascii")
        os.chmod(key_path, 0o600)
        subprocess.run(
            [
                "openssl", "req", "-new", "-x509",
                "-key", str(key_path),
                "-subj", "/CN=Android Debug/O=Android/C=US",
                "-set_serial", "1",
                "-not_before", "20240101000000Z",
                "-not_after", "20540101000000Z",
                "-sha256",
                "-out", str(cert_path),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        if out.exists():
            out.unlink()
        subprocess.run(
            [
                "openssl", "pkcs12", "-export",
                "-inkey", str(key_path),
                "-in", str(cert_path),
                "-name", alias,
                "-passout", f"pass:{password}",
                "-out", str(out),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    if len(args) not in (1, 3):
        print("usage: gen-debug-keystore.py OUT_P12 [ALIAS PASSWORD]", file=sys.stderr)
        return 2
    out_path = args[0]
    alias = args[1] if len(args) == 3 else "androiddebugkey"
    password = args[2] if len(args) == 3 else "android"
    generate(out_path, alias=alias, password=password)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
