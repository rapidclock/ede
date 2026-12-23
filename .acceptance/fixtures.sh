#!/bin/sh
# Tab grouping live-acceptance fixtures. Usage: sh fixtures.sh [ROOT]
# Creates ROOT (default /tmp/ede-tabs) with two isolated profiles and the
# files to open, and prints the env to export. Safe to rerun: it starts fresh.
# ROOT must be absent, empty, or an earlier run's tree (it holds the marker
# file .ede-tabs); any other directory is refused, never removed.
set -eu
ROOT=${1:-/tmp/ede-tabs}
MARKER="$ROOT/.ede-tabs"
if [ -e "$ROOT" ] || [ -L "$ROOT" ]; then
    if [ -f "$MARKER" ] && [ ! -L "$ROOT" ]; then
        rm -rf "$ROOT"
    elif [ -d "$ROOT" ] && [ ! -L "$ROOT" ] && [ -z "$(ls -A "$ROOT")" ]; then
        rmdir "$ROOT"
    else
        echo "fixtures.sh: $ROOT exists and is not an earlier fixture tree; refusing" >&2
        exit 1
    fi
fi
mkdir -p "$ROOT"
: > "$MARKER"
# Two profiles: the second is for the cross-version checks.
mkdir -p "$ROOT/state" "$ROOT/config" "$ROOT/state2" "$ROOT/config2"
chmod 700 "$ROOT/state" "$ROOT/state2"
# 150 small source files in three languages, and one more for the refusal.
F="$ROOT/files"
mkdir -p "$F" "$ROOT/more"
i=1
while [ $i -le 50 ]; do
    n=$(printf '%03d' $i)
    printf '// needle %s\nfn main() {\n    println!("%s");\n}\n' "$n" "$n" > "$F/r$n.rs"
    printf '# needle %s\ndef main() -> None:\n    print("%s")\n' "$n" "$n" > "$F/p$n.py"
    printf '# needle %s\n\nSome *text* and `code`.\n' "$n" > "$F/m$n.md"
    i=$((i + 1))
done
printf 'one too many\n' > "$ROOT/more/extra.txt"
# Two more full sessions for the three-session check.
for s in b c; do
    mkdir -p "$ROOT/more/$s"
    i=1
    while [ $i -le 150 ]; do
        printf 'needle %s %s\n' "$s" "$i" > "$ROOT/more/$s/$s$(printf '%03d' $i).txt"
        i=$((i + 1))
    done
done
# Wide-character names, and one large file (about 200 MiB).
printf 'wide one\n' > "$ROOT/more/日本語のメモ.md"
printf 'wide two\n' > "$ROOT/more/한국어-노트.txt"
awk 'BEGIN { for (i = 1; i <= 3500000; i++) printf "%08d The quick brown fox jumps over the lazy dog.\n", i }' > "$ROOT/more/large.txt"
# A folder session's project.
mkdir -p "$ROOT/proj/src" "$ROOT/proj/docs"
for n in main lib app ui; do printf '// needle %s\n' "$n" > "$ROOT/proj/src/$n.rs"; done
printf '# needle\n' > "$ROOT/proj/docs/notes.md"
echo "export EDE_STATE_DIR=$ROOT/state XDG_CONFIG_HOME=$ROOT/config"
echo "# second profile: EDE_STATE_DIR=$ROOT/state2 XDG_CONFIG_HOME=$ROOT/config2"
echo "# then: ede $F/*"
