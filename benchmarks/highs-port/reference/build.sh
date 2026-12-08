#!/usr/bin/env bash
# Build the clean HiGHS release CLI and the process-isolated Stage 0 probe.
set -euo pipefail

if [[ $# != 2 ]]; then
  echo "Usage: $0 HIGHS_SOURCE BUILD_DIR" >&2
  exit 2
fi

probe_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
source_dir="$(realpath -- "$1")"
build_dir="$(realpath -m -- "$2")"
pin=f3f113d230429a8c0014b12ab0dd1a3847e58c55
if [[ "$(git -C "$source_dir" rev-parse HEAD)" != "$pin" ]]; then
  echo "HiGHS source must be pinned to $pin (v1.16.0)" >&2
  exit 2
fi
if [[ -n "$(git -C "$source_dir" status --porcelain --untracked-files=no)" ]]; then
  echo "HiGHS tracked source must match the pinned release" >&2
  exit 2
fi

generator=()
if command -v ninja >/dev/null; then
  generator=(-G Ninja)
fi
cmake "${generator[@]}" -S "$source_dir" -B "$build_dir" \
  -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF \
  -DBUILD_EXAMPLES=OFF -DBUILD_SHARED_EXTRAS_LIB=OFF -DZLIB=OFF
cmake --build "$build_dir" --parallel "${HIGHS_BUILD_JOBS:-4}"

"${CXX:-c++}" -std=c++17 -O2 -DNDEBUG \
  -I"$source_dir/highs" -I"$source_dir/extern" -I"$build_dir" \
  "$probe_dir/decision_probe.cpp" \
  -Wl,--start-group "$build_dir/lib/libhighs.a" "$build_dir/lib/libhighs_extras.a" \
  -Wl,--end-group -pthread -ldl -o "$build_dir/decision_probe"
