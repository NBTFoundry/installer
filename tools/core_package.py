#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""Package and independently verify signed phone installer actions (NBTCORE1)."""
import argparse
import hashlib
import re
import struct
import subprocess
from pathlib import Path

MAX = 2 * 1024 * 1024
ORDER = ("version", "sequence", "platform", "host", "size", "sha256")

def sequence(version):
    if not re.fullmatch(r"(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})", version):
        raise ValueError("invalid version")
    a, b, c = map(int, version.split("."))
    value = a*1000000 + b*1000 + c
    if value == 0:
        raise ValueError("invalid sequence")
    return value

def sign(payload, version, host, key, public):
    expected = Path(public).read_bytes()
    paired = subprocess.check_output(["openssl", "pkey", "-in", str(key), "-pubout"], stderr=subprocess.DEVNULL)
    if paired != expected:
        raise ValueError("installer core signing key does not match public key")
    payload.decode("utf-8", errors="strict")
    if not payload or b"\0" in payload or host not in range(1, 17):
        raise ValueError("invalid payload or host")
    manifest = (f"version={version}\nsequence={sequence(version)}\nplatform=phone-js\nhost={host}\n"
                f"size={len(payload)}\nsha256={hashlib.sha256(payload).hexdigest()}\n").encode("ascii")
    signed = b"NBTCORE1" + struct.pack(">II", len(manifest), 384) + manifest
    signature = subprocess.check_output(["openssl", "dgst", "-sha256", "-sign", str(key)], input=signed)
    if len(signature) != 384 or len(signed) + 384 + len(payload) > MAX:
        raise ValueError("invalid key size or package size")
    return signed + signature + payload

def read_core(path, public):
    # File size and read bound both apply, even if a file changes while being read.
    with Path(path).open("rb") as stream:
        data = stream.read(MAX + 1)
    if not 401 <= len(data) <= MAX or data[:8] != b"NBTCORE1":
        raise ValueError("invalid core header")
    size, sigsize = struct.unpack(">II", data[8:16])
    end, start = 16 + size, 16 + size + sigsize
    if not 1 <= size <= 4096 or sigsize != 384 or start >= len(data):
        raise ValueError("invalid core lengths")
    text = data[16:end].decode("ascii")
    if not text.endswith("\n") or any(c != "\n" and not " " <= c <= "~" for c in text):
        raise ValueError("invalid core manifest")
    lines = text[:-1].split("\n")
    if len(lines) != len(ORDER) or any(not line.startswith(name + "=") for line, name in zip(lines, ORDER)):
        raise ValueError("invalid core fields")
    fields = {name: line[len(name)+1:] for name, line in zip(ORDER, lines)}
    if (fields["sequence"] != str(sequence(fields["version"])) or fields["platform"] != "phone-js"
            or fields["host"] not in map(str, range(1, 17)) or fields["size"] != str(len(data)-start)
            or fields["sha256"] != hashlib.sha256(data[start:]).hexdigest()):
        raise ValueError("invalid core metadata or digest")
    source = data[start:].decode("utf-8", errors="strict")
    if "\0" in source:
        raise ValueError("invalid core source")
    # Only public data is written by signature verification.
    import tempfile
    with tempfile.TemporaryDirectory() as work:
        sig = Path(work, "sig"); sig.write_bytes(data[end:start])
        result = subprocess.run(["openssl", "dgst", "-sha256", "-verify", str(public), "-signature", str(sig)],
                                input=data[:end], capture_output=True, check=False)
        if result.returncode:
            raise ValueError("bad core signature")
    return {"version": fields["version"], "sequence": int(fields["sequence"]), "host": int(fields["host"])}

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("payload", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--host", type=int, default=1)
    parser.add_argument("--key", required=True, type=Path)
    parser.add_argument("--public", default=Path(__file__).resolve().parents[1] / "release/installer-core-public.pem", type=Path)
    args = parser.parse_args()
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_bytes(sign(args.payload.read_bytes(), args.version, args.host, args.key, args.public))
    read_core(args.output, args.public)

if __name__ == "__main__":
    main()
