#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export RUSTFLAGS="--remap-path-prefix=$HOME=~ --remap-path-prefix=$PWD=."

build() {
    output=$1
    shift
    cargo build --locked -p diskbloom-browser --target-dir target \
        --target wasm32-unknown-unknown --profile browser "$@"
    cp target/wasm32-unknown-unknown/browser/diskbloom_browser.wasm "$output"
}

build docs/demo/browser.wasm
build web/browser.wasm --features local
