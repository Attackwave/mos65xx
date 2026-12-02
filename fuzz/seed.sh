#!/bin/sh
# Seed the corpus of a fuzz target whose inputs libFuzzer cannot reach on
# its own, and print the options it needs. Run from the repository root:
#
#     flags=$(sh fuzz/seed.sh nes)
#     cargo fuzz run nes -- $flags
#
# The `nes` target takes an iNES file of at least 8K of PRG, longer than
# the 4096 bytes libFuzzer grows inputs to by default: without seeds and a
# larger -max_len it never gets past the header.
set -eu

byte() {
    printf "\\$(printf %03o "$1")"
}

case "${1:-}" in
nes)
    dir=fuzz/corpus/nes
    mkdir -p "$dir"
    # A selector byte (trace, follow bank switches, 6502X), the header with
    # the PRG size in 16K units and the mapper number, then a PRG of random
    # bytes whose last bank resets to $C000.
    seed() {
        name=$1 units=$2 mapper=$3
        {
            byte 161
            printf 'NES\032'
            byte "$units"
            byte 0
            byte $(((mapper & 15) << 4))
            byte $((mapper & 240))
            head -c 8 /dev/zero
            head -c $((units * 16384 - 4)) /dev/urandom
            byte 0
            byte 192
            byte 0
            byte 192
        } > "$dir/seed-$name"
    }
    seed nrom 1 0
    seed mmc1 8 1
    seed uxrom 4 2
    seed mmc3 4 4
    seed axrom 4 7
    # The largest seed and some room to grow.
    echo "-max_len=140000"
    ;;
esac
