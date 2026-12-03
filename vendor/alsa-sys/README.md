# alsa-sys (run-time loading)

A replacement for [alsa-sys](https://github.com/diwic/alsa-sys) 0.4.0, patched
into rat-commander's build (`[patch.crates-io]` in the top-level `Cargo.toml`).
It has upstream's API, but opens `libasound.so.2` with `dlopen` the first time
an ALSA function is called rather than linking it, so `rc` runs where the ALSA
library is not installed — audio playback then reports that it is unavailable —
and building needs no ALSA headers.

`src/generated.rs` is upstream's bindgen output passed through
`regenerate.py`. When upgrading, bump the version in `Cargo.toml` to match the
alsa-sys the `alsa` crate asks for, and regenerate:

    python3 regenerate.py ~/.cargo/registry/src/*/alsa-sys-<version>/src/generated.rs > src/generated.rs

Upstream is MIT licensed (see `LICENSE`).
