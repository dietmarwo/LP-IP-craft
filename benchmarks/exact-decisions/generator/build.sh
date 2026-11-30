#!/usr/bin/env bash
# Builds the pinned exact SCIP and the VIPR checker used by exact_scip.py.
# Tested on Ubuntu 24.04 with gcc 13.3 and two cores; about 25 minutes.
#
#   sudo apt-get install -y cmake g++ libgmp-dev libmpfr-dev libboost-dev libtbb-dev
#   bash generator/build.sh /opt/exact-scip
#
# Binaries: $PREFIX/build/scip/bin/scip, $PREFIX/build/vipr/viprchk and viprcomp.
# The SCIP `make install` step is skipped: it rebuilds the shared library on
# one core, and exact_scip.py only needs the executable.
set -euo pipefail
PREFIX=$(realpath -m "${1:?usage: build.sh PREFIX}")
LOCK=$(dirname "$0")/lock.json
mkdir -p "$PREFIX/src" "$PREFIX/build" "$PREFIX/install"
pin() { python3 -c "import json,sys; print(json.load(open(sys.argv[1]))['sources'][sys.argv[2]][sys.argv[3]])" "$LOCK" "$1" "$2"; }
for name in scip soplex papilo vipr; do
  dir="$PREFIX/src/$name"
  if [ ! -d "$dir" ]; then
    git clone -q "https://github.com/scipopt/$name" "$dir"
  fi
  git -C "$dir" checkout -q "$(pin "$name" commit)"
done
I="$PREFIX/install"
cmake -S "$PREFIX/src/soplex" -B "$PREFIX/build/soplex" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$I" -DGMP=on -DBOOST=on -DMPFR=on
cmake --build "$PREFIX/build/soplex" -j2 && cmake --install "$PREFIX/build/soplex"
cmake -S "$PREFIX/src/papilo" -B "$PREFIX/build/papilo" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$I" -DGMP=on -DQUADMATH=off -DTBB=on -DBUILD_TESTING=off -DLUSOL=off
cmake --build "$PREFIX/build/papilo" -j2 && cmake --install "$PREFIX/build/papilo"
cmake -S "$PREFIX/src/scip" -B "$PREFIX/build/scip" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$I" -DLPS=spx -DLPSEXACT=spx -DEXACTSOLVE=on -DSOPLEX_DIR="$I" \
  -DPAPILO=on -DPAPILO_DIR="$I" -DGMP=on -DBOOST=on -DMPFR=on -DZIMPL=off -DIPOPT=off \
  -DREADLINE=off -DTPI=none -DAUTOBUILD=off
cmake --build "$PREFIX/build/scip" -j2 --target scip
cmake -S "$PREFIX/src/vipr/code" -B "$PREFIX/build/vipr" -DCMAKE_BUILD_TYPE=Release \
  -DSOPLEX_DIR="$I/lib/cmake/soplex"
cmake --build "$PREFIX/build/vipr" -j2 --target viprchk viprcomp
"$PREFIX/build/scip/bin/scip" -v | head -1
