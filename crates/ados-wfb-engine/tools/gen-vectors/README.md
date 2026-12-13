# Test-vector generators

These programs produce the fixtures in `../../tests/fixtures/`. Cargo never
builds them; rerun `bash gen.sh` only when a fixture needs to change, and commit
the regenerated JSON. They read the vendored sources under `vendor/wfb-ng/`, so
they run from a checkout that still has that submodule.

| Fixture | Generator | Contents |
|---|---|---|
| `fec.json` | `gen_fec.c`, linked against `vendor/wfb-ng/src/zfex.c` | Primary and parity blocks for (k, n) = (1, 2), (8, 12), (8, 10), and the primaries recovered for several erasure patterns |
| `crypto.json` | `gen_crypto.py`, through PyNaCl | Seeded and password-based key files, session packets (`crypto_box_easy`), data packets (`crypto_aead_chacha20poly1305_encrypt`, 8-byte nonce), and a FEC 1/2 packet stream |
| `link_domain.json` | `gen_crypto.py` | Link ids computed by `hash_link_domain` in `vendor/wfb-ng/wfb_ng/services.py` |

All keys are synthetic, computed from fixed labels.

## Toolchain

The generators use `zig cc` for the C driver and `uv run --with pynacl` for
the crypto script, instead of one C program linked against a system libsodium:
the development host has no libsodium installation, while zig and uv need
nothing system-wide. PyNaCl binds libsodium itself, so the crypto vectors come
from the same library calls the C tools make.
