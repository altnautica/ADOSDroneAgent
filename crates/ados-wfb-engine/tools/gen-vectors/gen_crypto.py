"""Crypto and link-id test vectors for ados-wfb-engine.

Every key here is synthetic: computed from fixed labels, never real key material.
libsodium is reached through PyNaCl, so the expected bytes come from the same
primitives the wfb-ng binaries call:

* crypto_box_seed_keypair, and the password path (argon2i, then two seeded
  keypairs) for the 64-byte key files;
* crypto_box_easy for the session packet (type 0x02 | 24-byte nonce | box);
* crypto_aead_chacha20poly1305_encrypt (original 8-byte-nonce construction) for
  data packets (type 0x01 | big-endian (block_idx << 8 | fragment_idx) | sealed
  fragment), the 9-byte header doubling as associated data and its last eight
  bytes as the nonce.

Link ids come from executing hash_link_domain out of the services.py given on
the command line, so the expectation is the Python implementation itself.
"""

import argparse
import ast
import hashlib
import json
import pathlib
import struct

import nacl.bindings as nb
import nacl.pwhash.argon2i as argon2i

PACKET_DATA = 0x01
PACKET_SESSION = 0x02
FEC_VDM_RS = 0x01
FLAG_FEC_ONLY = 0x01
KEYGEN_SALT = b"wifibroadcastkey"


def synthetic(label: str, size: int = 32) -> bytes:
    out = b""
    counter = 0
    while len(out) < size:
        out += hashlib.sha256(f"ados-wfb-engine synthetic {label} {counter}".encode()).digest()
        counter += 1
    return out[:size]


def keypair_from_seed(seed: bytes) -> dict:
    public, secret = nb.crypto_box_seed_keypair(seed)
    return {"seed": seed.hex(), "public": public.hex(), "secret": secret.hex()}


def key_files(drone: dict, gs: dict) -> dict:
    return {
        "drone_key": drone["secret"] + gs["public"],
        "gs_key": gs["secret"] + drone["public"],
    }


def session_packet(epoch, channel_id, k, n, session_key, nonce, sender_secret, receiver_public, tags=b""):
    plain = struct.pack(">QIBBB", epoch, channel_id, FEC_VDM_RS, k, n) + session_key + tags
    boxed = nb.crypto_box_easy(plain, nonce, receiver_public, sender_secret)
    return bytes([PACKET_SESSION]) + nonce + boxed


def wpacket(flags: int, payload: bytes) -> bytes:
    return struct.pack(">BH", flags, len(payload)) + payload


def data_packet(session_key: bytes, block_idx: int, fragment_idx: int, plaintext: bytes) -> bytes:
    header = bytes([PACKET_DATA]) + struct.pack(">Q", (block_idx << 8) | fragment_idx)
    sealed = nb.crypto_aead_chacha20poly1305_encrypt(plaintext, header, header[1:], session_key)
    return header + sealed


def load_hash_link_domain(services_path: pathlib.Path):
    tree = ast.parse(services_path.read_text(encoding="utf-8"))
    func = next(
        node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "hash_link_domain"
    )
    module = ast.Module(body=[func], type_ignores=[])
    scope = {"hashlib": hashlib}
    exec(compile(module, str(services_path), "exec"), scope)
    return scope["hash_link_domain"]


def build_keys() -> dict:
    drone = keypair_from_seed(synthetic("drone seed"))
    gs = keypair_from_seed(synthetic("gs seed"))

    password = "synthetic-test-password"
    seed = argon2i.kdf(
        64,
        password.encode(),
        KEYGEN_SALT,
        opslimit=argon2i.OPSLIMIT_INTERACTIVE,
        memlimit=argon2i.MEMLIMIT_INTERACTIVE,
    )
    pw_drone = keypair_from_seed(seed[:32])
    pw_gs = keypair_from_seed(seed[32:])

    return {
        "seeded": {"drone": drone, "gs": gs, **key_files(drone, gs)},
        "password": {
            "password": password,
            "salt": KEYGEN_SALT.decode(),
            "opslimit": argon2i.OPSLIMIT_INTERACTIVE,
            "memlimit": argon2i.MEMLIMIT_INTERACTIVE,
            "seed": seed.hex(),
            "drone": pw_drone,
            "gs": pw_gs,
            **key_files(pw_drone, pw_gs),
        },
    }


def build_sessions(keys: dict) -> list:
    drone = keys["seeded"]["drone"]
    gs = keys["seeded"]["gs"]
    cases = [
        ("drone_video", 0, (0x0A0B0C << 8) | 0x00, 8, 12, drone, gs, b""),
        ("drone_control", 7, (0x0A0B0C << 8) | 0x01, 1, 2, drone, gs, b""),
        ("gs_uplink", 0, (0x0A0B0C << 8) | 0x81, 1, 2, gs, drone, b""),
        # One TLV attribute after the fixed fields: id 1, little-endian length 3.
        ("drone_tagged", 3, (0x0A0B0C << 8) | 0x02, 8, 10, drone, gs, bytes([1, 3, 0, 0xAA, 0xBB, 0xCC])),
    ]
    out = []
    for name, epoch, channel_id, k, n, sender, receiver, tags in cases:
        session_key = synthetic(f"session key {name}")
        nonce = synthetic(f"session nonce {name}", 24)
        packet = session_packet(
            epoch,
            channel_id,
            k,
            n,
            session_key,
            nonce,
            bytes.fromhex(sender["secret"]),
            bytes.fromhex(receiver["public"]),
            tags,
        )
        out.append(
            {
                "name": name,
                "sender": "drone" if sender is drone else "gs",
                "epoch": epoch,
                "channel_id": channel_id,
                "fec_k": k,
                "fec_n": n,
                "session_key": session_key.hex(),
                "nonce": nonce.hex(),
                "tags": tags.hex(),
                "packet": packet.hex(),
            }
        )
    return out


def build_data_packets() -> list:
    session_key = synthetic("session key data")
    big = bytes(i % 251 for i in range(1445))
    cases = [
        ("first_fragment", 0, 0, wpacket(0, b"hello wfb")),
        ("mtu_payload", 5, 3, wpacket(0, big)),
        ("max_block_idx", (1 << 55) - 1, 11, wpacket(0, b"\x00\x01\x02")),
        ("fec_only_close", 9, 2, wpacket(FLAG_FEC_ONLY, b"")),
        ("parity_fragment", 9, 9, synthetic("parity bytes", 64)),
    ]
    return [
        {
            "name": name,
            "session_key": session_key.hex(),
            "block_idx": block_idx,
            "fragment_idx": fragment_idx,
            "plaintext": plaintext.hex(),
            "packet": data_packet(session_key, block_idx, fragment_idx, plaintext).hex(),
        }
        for name, block_idx, fragment_idx, plaintext in cases
    ]


def build_stream(keys: dict) -> dict:
    """A FEC 1/2 stream: with k = 1 the single parity fragment equals the data fragment."""
    drone = keys["seeded"]["drone"]
    gs = keys["seeded"]["gs"]
    channel_id = (0x0A0B0C << 8) | 0x01
    session_key = synthetic("session key stream")
    nonce = synthetic("session nonce stream", 24)
    session = session_packet(
        0, channel_id, 1, 2, session_key, nonce, bytes.fromhex(drone["secret"]), bytes.fromhex(gs["public"])
    )
    payloads = [b"control frame zero", b"control frame one", b"control frame two"]
    blocks = []
    for block_idx, payload in enumerate(payloads):
        plain = wpacket(0, payload)
        blocks.append(
            {
                "payload": payload.hex(),
                "data": data_packet(session_key, block_idx, 0, plain).hex(),
                "parity": data_packet(session_key, block_idx, 1, plain).hex(),
            }
        )
    return {"channel_id": channel_id, "session": session.hex(), "blocks": blocks}


def build_link_domains(services_path: pathlib.Path) -> dict:
    hash_link_domain = load_hash_link_domain(services_path)
    domains = ["drone_bind", "default", "ados-gs-mesh", "", "wfb-ng", "fleet-7", "дрон"]
    return {"cases": [{"domain": d, "link_id": hash_link_domain(d)} for d in domains]}


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--services", type=pathlib.Path, required=True)
    parser.add_argument("--out", type=pathlib.Path, required=True)
    args = parser.parse_args()

    keys = build_keys()
    crypto = {
        "generator": "tools/gen-vectors/gen_crypto.py",
        "keys": keys,
        "sessions": build_sessions(keys),
        "data_packets": build_data_packets(),
        "stream": build_stream(keys),
    }
    link = {"generator": "tools/gen-vectors/gen_crypto.py", **build_link_domains(args.services)}

    (args.out / "crypto.json").write_text(json.dumps(crypto, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    (args.out / "link_domain.json").write_text(
        json.dumps(link, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )


if __name__ == "__main__":
    main()
