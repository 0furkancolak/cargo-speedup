#!/usr/bin/env bash
# Checks correctness on ripgrep: builds 40 real commits in a row both ways and
# compares what the programs print, then runs ripgrep's own tests on a build
# made with `cargo speedup`. Takes about 4 minutes; COMMITS changes the number.
source "$(dirname "$0")/common.sh"
head=496a9db8afade4e21334133af92fabff15f7cf4e
checkout ripgrep https://github.com/BurntSushi/ripgrep $head 1000

build_plain() { cargo build --target-dir "$work/rg-plain"; }
build_fast() { "$speedup" speedup build --explain --target-dir "$work/rg-fast"; }
outputs() {
    local rg=$work/rg-$1/debug/rg
    "$rg" --sort path -n 'fn (\w+)<' crates
    "$rg" --help
    "$rg" --files --sort path -g '!*.md' .
    # The last lines are times.
    "$rg" --stats -c -i error --sort path crates | grep -v seconds
}

for commit in $(git log --no-merges --format=%h -n "${COMMITS:-40}" -- 'crates/*.rs' | tac); do
    git checkout -q "$commit"
    build_both
    report "$commit"
done
"$speedup" speedup test --workspace --target-dir "$work/rg-fast" >"$work/test.log" 2>&1 || status=1
grep -E '^test .*FAILED' "$work/test.log" || true
awk '/^test result/ { p += $4; f += $6 } END { print "ripgrep tests: " p " passed, " f " failed" }' "$work/test.log"
git checkout -q $head
exit $status
