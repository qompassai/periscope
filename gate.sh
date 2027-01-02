#!/bin/bash
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTC_WRAPPER=
cd "/home/phaedrus/.local/share/pax/serde-sweep-20270101/qompassai-periscope/." || exit 97
cargo test 2>&1 | tail -15 || exit 1
exit 0
