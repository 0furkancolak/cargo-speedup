#!/usr/bin/env bash
# Times `cargo speedup build` against `cargo build` on rust-analyzer.
#
#     bench/rust-analyzer.sh edits      single edits, 3 times each (~15 min)
#     bench/rust-analyzer.sh commits    16 real commits in a row (~20 min)
#
# RUNS and COMMITS change these numbers. Do not use the machine meanwhile.
source "$(dirname "$0")/common.sh"
what=${1:-edits}
export RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-1.101.0}
head=ccf1f4271bd2c72c4e70e963361b5c093e00cbbf
checkout rust-analyzer https://github.com/rust-lang/rust-analyzer $head 1000

build_plain() { cargo build --bin rust-analyzer --target-dir "$work/ra-plain"; }
build_fast() { "$speedup" speedup build --explain --bin rust-analyzer --target-dir "$work/ra-fast"; }
outputs() {
    local command
    for command in symbols highlight; do
        "$work/ra-$1/debug/rust-analyzer" $command <crates/syntax/src/validation.rs
    done
}

edit() { # what, file, line to insert after, text with N for a new number
    local i
    build_both # From the same state every time.
    for ((i = 0; i < ${RUNS:-3}; i++)); do
        git checkout -q "$2"
        sed -i "0,/$3/{/$3/a\\
${4//N/$RANDOM}
}" "$2"
        build_both
        report "$1"
    done
    git checkout -q "$2"
}

case $what in
edits)
    validation=crates/syntax/src/validation.rs
    edit "syntax: body" $validation '^fn validate_literal' 'let _e: u32 = N; let _ = _e;'
    edit "syntax: private fn" $validation '^mod block;' 'fn zz_N(x: u32) -> u32 { x }'
    edit "syntax: private items" $validation '^mod block;' \
        'use std::collections::BTreeMap as Zmap; #[derive(Debug)] struct ZzN(Zmap<u8, u8>); const ZC: usize = N; fn zz_f() -> usize { ZzN(Zmap::new()).0.len() + ZC }'
    edit "base-db: body" crates/base-db/src/change.rs 'pub fn apply' 'let _e: u64 = N * 3; let _ = _e;'
    edit "hir-ty: body" crates/hir-ty/src/representability.rs '^fn variant_representability' \
        'let _e: u32 = N; let _ = _e;'
    ;;
commits)
    # Not chosen: simply the last ones that touch the source of a crate.
    list=$(git log --no-merges --format=%h -n "${COMMITS:-16}" -- 'crates/*/src/*.rs' | tac)
    git checkout -q "$(head -n 1 <<<"$list")~1"
    build_both
    plain_total=0 fast_total=0
    for commit in $list; do
        git checkout -q "$commit"
        build_both
        report "$commit"
        plain_total=$((plain_total + plain_ms)) fast_total=$((fast_total + fast_ms))
    done
    echo "total: plain $((plain_total / 1000)) s, fast $((fast_total / 1000)) s"
    git checkout -q $head
    ;;
*)
    echo "usage: $0 [edits|commits]" >&2
    exit 2
    ;;
esac
exit $status
