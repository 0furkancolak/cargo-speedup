#!/usr/bin/env bash
# Shows what `cargo speedup build` does and why, next to plain `cargo build`.
# Makes a small workspace in target/demo and edits it in four ways. The crates
# are generated and only there to take time; for a real project, see README.md.
#
#     app -> report, search, export, stats -> parser -> core
set -euo pipefail
cd "$(dirname "$0")"
cargo build --release --quiet --target-dir target
speedup=$PWD/target/release/cargo-speedup
rm -rf target/demo
mkdir -p target/demo
cd target/demo
# As on a developer's machine. Cargo turns this off by itself in CI.
export CARGO_INCREMENTAL=1

crate() { # name, dependencies...
    local name=$1 dep i
    shift
    mkdir -p "$name/src"
    printf '[package]\nname = "%s"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n' "$name" >"$name/Cargo.toml"
    for dep in "$@"; do echo "$dep = { path = \"../$dep\" }" >>"$name/Cargo.toml"; done
    for ((i = 0; i < size; i++)); do
        cat <<EOF
pub fn work_$i(n: u64) -> String {
    let mut v: Vec<(u64, String)> = (0..n).map(|x| (x ^ $i, format!("{x:?} {}", x * $i))).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v.iter().filter(|p| p.0 % 3 == 0).map(|p| format!("{:>4}|{}", p.0, p.1)).collect::<Vec<_>>().join(",")
}
EOF
    done >"$name/src/lib.rs"
}

printf '[workspace]\nmembers = ["*"]\nexclude = ["target"]\nresolver = "2"\n' >Cargo.toml
size=30 # The edited crate has to be compiled either way.
crate core_lib
size=250
crate parser core_lib
for c in report search export stats; do crate $c parser core_lib; done
crate app report search export stats parser core_lib
echo 'pub mod greet;' >>core_lib/src/lib.rs
echo 'pub fn hello() -> String { core_lib::greet::greeting("parser") }' >>parser/src/lib.rs
rm app/src/lib.rs
echo 'fn main() { println!("{} / {}", core_lib::greet::greeting("app"), parser::hello()); }' >app/src/main.rs

now() { perl -MTime::HiRes=time -e 'printf "%d", time * 1000'; }
seconds() { awk "BEGIN { printf \"%.1f\", $1 / 1000 }"; }

step() { # title, then the new greet.rs on stdin
    echo
    echo "=== $1"
    cat >core_lib/src/greet.rs
    sed 's/^/    | /' core_lib/src/greet.rs
    local a b c
    a=$(now)
    cargo build --quiet --target-dir target/plain
    b=$(now)
    "$speedup" speedup build --explain --quiet --target-dir target/fast
    c=$(now)
    echo "  cargo build:          $(seconds $((b - a)))s"
    echo "  cargo speedup build:  $(seconds $((c - b)))s"
    local plain fast
    plain=$(target/plain/debug/app)
    fast=$(target/fast/debug/app)
    if [ "$plain" != "$fast" ]; then
        echo "The programs differ: '$plain' and '$fast'" >&2
        exit 1
    fi
    echo "  both programs print:  $fast"
}

step "First build: everything is compiled" <<'EOF'
pub fn greeting(name: &str) -> String {
    format!("Hello, {name}")
}
EOF
step "A function body changes: nobody above core_lib can see that" <<'EOF'
pub fn greeting(name: &str) -> String {
    format!("Good morning, {name}!")
}
EOF
step "Private helpers are added: still invisible" <<'EOF'
use std::collections::BTreeMap;

struct Names(BTreeMap<String, String>);

fn nice(name: &str) -> String {
    let names = Names(BTreeMap::from([("app".into(), "dear app".into())]));
    names.0.get(name).cloned().unwrap_or(name.into())
}

pub fn greeting(name: &str) -> String {
    format!("Good morning, {}!", nice(name))
}
EOF
step "A public function is added: everything above must be compiled again" <<'EOF'
pub fn farewell() {}

pub fn greeting(name: &str) -> String {
    format!("Good evening, {name}!")
}
EOF
