#!/usr/bin/env bash
# Run in the external Nix shell. The SDK checkout supplies source examples only.
set -euo pipefail
# CI exercises all three packages. Include full matches when changing a source pin.
case ${1:-} in
    --full)
        profile=(--release)
        filters=(setup::tests network::tests)
        ;;
    "")
        profile=()
        filters=(--skip unaided_stand --skip native_motion --skip autonomous_match
                 --skip nubots_goalkeeper --skip soccer::detections --skip soccer::perfect_world
                 --skip soccer::roboeireann_detections)
        ;;
    *) echo "Usage: $0 [--full]" >&2; exit 2 ;;
esac
here=$(cd "$(dirname "$0")" && pwd)
: "${BOOSTER_SDK_SOURCE:?Run this check in nix develop .#external}"
cd "$here/../../.."
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
cmake -S "$here/booster" -B "$build" -G Ninja -DBOOSTER_SDK_SOURCE="$BOOSTER_SDK_SOURCE"
cmake --build "$build" --parallel "${JOBS:-4}"
ctest --test-dir "$build" --output-on-failure
export PYTHONPATH="$build${PYTHONPATH:+:$PYTHONPATH}" PYTHONDONTWRITEBYTECODE=1
python3 "$here/smoke.py" -v
cargo clippy --locked -p simulator --all-targets --features external -- --deny warnings
cargo test --locked "${profile[@]}" -p simulator --features external --lib --bin simulator -- \
    lineup::tests team_selection:: external:: autoref::tests::mixed_match autoref::tests::external_datagrams \
    --include-ignored "${filters[@]}" --test-threads=1
