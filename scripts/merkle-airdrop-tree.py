#!/usr/bin/env python3
"""Build the merkle root and per-claimant proofs for the merkle-airdrop
template from an `address,amount` CSV.

Usage:
    scripts/merkle-airdrop-tree.py allowlist.csv [--out airdrop.json]

The CSV has one `address,amount` row per eligible claimant. A header row
(`address,amount`) is optional, blank rows are skipped, and `amount` is a
positive integer in the token's base units. Only `G...` accounts and `C...`
contracts are accepted, since those are the addresses `Address` can hold.

The output (stdout unless --out is given) is:

    {
      "root": "<64 hex chars: pass to initialize / set_root>",
      "claims": {
        "G...": {"amount": "100", "proof": ["<hex>", ...]}
      }
    }

Hashing mirrors templates/merkle-airdrop/src/lib.rs:
  leaf = sha256(xdr(address) || i128_be(amount))
  pair = sha256(min(a, b) || max(a, b))
A node left without a sibling on its level is promoted unchanged, which the
contract's `verify` accepts because it only hashes the siblings it is given.
Every proof is replayed against the root before anything is written.
Stdlib only.
"""
import argparse
import base64
import csv
import hashlib
import json
import re
import struct
import sys

SCV_ADDRESS = 18  # ScValType::SCV_ADDRESS, the discriminant of xdr(Address)
SC_ADDRESS_ACCOUNT = 0  # ScAddressType::SC_ADDRESS_TYPE_ACCOUNT
SC_ADDRESS_CONTRACT = 1  # ScAddressType::SC_ADDRESS_TYPE_CONTRACT
PUBLIC_KEY_ED25519 = 0  # PublicKeyType::PUBLIC_KEY_TYPE_ED25519
STRKEY_ACCOUNT_VERSION = 6 << 3  # version byte of a G... strkey
STRKEY_CONTRACT_VERSION = 2 << 3  # version byte of a C... strkey
STRKEY_LEN = 56
I128_MAX = 2**127 - 1


def fail(message):
    sys.exit(f"error: {message}")


def crc16_xmodem(data):
    crc = 0
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            crc = ((crc << 1) ^ 0x1021) if crc & 0x8000 else (crc << 1)
            crc &= 0xFFFF
    return crc


def address_xdr(address):
    """XDR of the ScVal the contract hashes, i.e. `claimant.to_xdr(&env)`."""
    if len(address) != STRKEY_LEN:
        raise ValueError(f"expected a {STRKEY_LEN}-character strkey")
    try:
        raw = base64.b32decode(address)
    except ValueError:
        raise ValueError("not a valid base32 strkey")
    version, payload = raw[0], raw[1:33]
    if crc16_xmodem(raw[:33]) != int.from_bytes(raw[33:35], "little"):
        raise ValueError("strkey checksum mismatch")
    if version == STRKEY_ACCOUNT_VERSION:
        sc_address = struct.pack(">II", SC_ADDRESS_ACCOUNT, PUBLIC_KEY_ED25519) + payload
    elif version == STRKEY_CONTRACT_VERSION:
        sc_address = struct.pack(">I", SC_ADDRESS_CONTRACT) + payload
    else:
        raise ValueError("only G... account and C... contract addresses are supported")
    return struct.pack(">I", SCV_ADDRESS) + sc_address


def leaf(address, amount):
    return hashlib.sha256(address_xdr(address) + amount.to_bytes(16, "big", signed=True)).digest()


def pair(a, b):
    lo, hi = (a, b) if a < b else (b, a)
    return hashlib.sha256(lo + hi).digest()


def build(leaves):
    """Every level of the tree, leaves first, root last."""
    layers = [leaves]
    while len(layers[-1]) > 1:
        layer = layers[-1]
        layers.append(
            [
                pair(layer[i], layer[i + 1]) if i + 1 < len(layer) else layer[i]
                for i in range(0, len(layer), 2)
            ]
        )
    return layers


def proof(layers, index):
    """Sibling hashes from leaf `index` up to the root; promoted nodes add none."""
    siblings = []
    for layer in layers[:-1]:
        sibling = index ^ 1
        if sibling < len(layer):
            siblings.append(layer[sibling])
        index //= 2
    return siblings


def read_allowlist(path):
    entries = {}
    try:
        f = open(path, newline="")
    except OSError as e:
        fail(f"cannot open {path}: {e.strerror}")
    with f:
        for lineno, row in enumerate(csv.reader(f), start=1):
            if not any(cell.strip() for cell in row):
                continue
            if len(row) != 2:
                fail(f"{path}:{lineno}: expected 'address,amount', found {len(row)} columns")
            address, amount_text = (cell.strip() for cell in row)
            if (address, amount_text) == ("address", "amount"):
                continue
            if not re.fullmatch(r"[0-9]+", amount_text):
                fail(f"{path}:{lineno}: amount {amount_text!r} is not a whole number")
            amount = int(amount_text)
            if not 0 < amount <= I128_MAX:
                fail(f"{path}:{lineno}: amount must be greater than 0")
            try:
                address_xdr(address)
            except ValueError as e:
                fail(f"{path}:{lineno}: {address!r}: {e}")
            if address in entries:
                fail(f"{path}:{lineno}: duplicate address {address}")
            entries[address] = amount
    if not entries:
        fail(f"{path} has no address,amount rows")
    return entries


def main():
    parser = argparse.ArgumentParser(
        description="Build the merkle root and per-claimant proofs for the merkle-airdrop template."
    )
    parser.add_argument("csv", help="allowlist CSV with address,amount rows")
    parser.add_argument(
        "--out", default="-", help="write the JSON here instead of stdout (default: stdout)"
    )
    args = parser.parse_args()

    entries = read_allowlist(args.csv)
    leaves = [leaf(address, amount) for address, amount in entries.items()]
    layers = build(leaves)
    root = layers[-1][0]

    claims = {}
    for index, (address, amount) in enumerate(entries.items()):
        siblings = proof(layers, index)
        node = leaves[index]
        for sibling in siblings:
            node = pair(node, sibling)
        if node != root:
            fail(f"internal error: proof for {address} does not reproduce the root")
        claims[address] = {"amount": str(amount), "proof": [s.hex() for s in siblings]}

    text = json.dumps({"root": root.hex(), "claims": claims}, indent=2) + "\n"
    if args.out == "-":
        sys.stdout.write(text)
    else:
        try:
            with open(args.out, "w") as f:
                f.write(text)
        except OSError as e:
            fail(f"cannot write {args.out}: {e.strerror}")
        print(f"wrote {args.out}: {len(claims)} claims, root {root.hex()}", file=sys.stderr)


if __name__ == "__main__":
    main()
