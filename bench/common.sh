# Shared by the scripts next to it. Needs bash, git, GNU sed and coreutils.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=$root/target/bench
mkdir -p "$work"
(cd "$root" && cargo build --release --quiet --target-dir target)
speedup=$root/target/release/cargo-speedup

checkout() { # name, url, commit, depth: a clone in $work/name, and go there
    if [ ! -d "$work/$1" ]; then
        git init -q "$work/$1"
        git -C "$work/$1" fetch -q --depth "$4" "$2" "$3"
    fi
    cd "$work/$1"
    git checkout -qf "$3"
}

now() { date +%s%3N; }

turn=0
# Sets plain_ms and fast_ms. Who goes first alternates. Uses the functions
# `build_plain` and `build_fast`; the log of the latter is in $work/fast.log.
build_both() {
    local a b c first=plain second=fast
    turn=$((turn + 1))
    if [ $((turn % 2)) = 1 ]; then first=fast second=plain; fi
    a=$(now)
    build_$first >"$work/$first.log" 2>&1 || failed $first
    b=$(now)
    build_$second >"$work/$second.log" 2>&1 || failed $second
    c=$(now)
    if [ $first = plain ]; then
        plain_ms=$((b - a)) fast_ms=$((c - b))
    else
        fast_ms=$((b - a)) plain_ms=$((c - b))
    fi
}

failed() {
    cat "$work/$1.log" >&2
    exit 1
}

# Runs `outputs plain` and `outputs fast`, which use the built programs.
same_outputs() {
    [ "$(outputs plain | sha256sum)" = "$(outputs fast | sha256sum)" ]
}

report() { # what was built
    local out=same
    same_outputs || { out=DIFFERENT; status=1; }
    printf '%-28s plain %6d ms  fast %6d ms  output %s  skipped %2d  retries %d\n' "$1" \
        "$plain_ms" "$fast_ms" "$out" \
        "$(grep -c '^  skipped' "$work/fast.log" || true)" \
        "$(grep -c 'full rebuild' "$work/fast.log" || true)"
}

status=0
