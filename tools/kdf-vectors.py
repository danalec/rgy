#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Generate the HMAC and PBKDF2 test vectors with a reference implementation.

The vectors are the RFC's, but the BYTES were transcribed by hand into the
test -- and a hand-transcribed vector is a vector that can be wrong. It was
wrong twice: once for HMAC and once for PBKDF2, and each time the correct
implementation looked broken.

So the vectors are generated here, from Python's `hmac` and `hashlib`, and
pasted into the test. The generator is in the tree so the premise can be
checked again.

Run: python tools/kdf-vectors.py
"""

import hashlib
import hmac


def rust_bytes(name: str, data: bytes) -> str:
    rows = []
    for index in range(0, len(data), 12):
        row = ", ".join(f"0x{byte:02x}" for byte in data[index : index + 12])
        rows.append(f"            {row},")
    body = "\n".join(rows)
    return f"        let {name}: [u8; {len(data)}] = [\n{body}\n        ];"


CASES = [
    ("case_1", bytes([0x0B] * 20), b"Hi There"),
    ("case_2", b"Jefe", b"what do ya want for nothing?"),
    (
        "case_6",
        bytes([0xAA] * 131),
        b"Test Using Larger Than Block-Size Key - Hash Key First",
    ),
]

PBKDF2_CASES = [
    ("one", b"password", b"salt", 1, 32),
    ("two", b"password", b"salt", 2, 32),
    ("many", b"password", b"salt", 4096, 32),
    (
        "long",
        b"passwordPASSWORDpassword",
        b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
        4096,
        40,
    ),
]

print("/// The HMAC-SHA256 vectors (RFC 4231).")
for name, key, message in CASES:
    digest = hmac.new(key, message, hashlib.sha256).digest()
    print(f"    // {name}")
    print(rust_bytes(name, digest))
    print()

print("/// The PBKDF2-HMAC-SHA256 vectors (RFC 6070).")
for name, passphrase, salt, iterations, length in PBKDF2_CASES:
    derived = hashlib.pbkdf2_hmac("sha256", passphrase, salt, iterations, length)
    print(f"    // {name}: {iterations} iterations, {length} bytes")
    print(rust_bytes(name, derived))
    print()
