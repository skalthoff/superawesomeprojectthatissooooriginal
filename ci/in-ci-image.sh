#!/usr/bin/env bash
# Run a command (cargo, or a binary it built) inside the CI toolchain image
# on a self-hosted runner. The checkout and $RUNNER_TEMP are mounted at
# their own paths; the cargo target dir and registry persist on the host:
#
#   ~/.cache/jellyfin-rs-ci/target-<runner>   (one per runner: a runner takes
#                                              one job at a time, so nothing
#                                              else rebuilds or deletes it
#                                              mid-job)
#   ~/.cache/jellyfin-rs-ci/cargo-home        (registry and git checkouts)
#
# Inside, the target dir is /ci/target.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
cache=${JF_CI_CACHE:-$HOME/.cache/jellyfin-rs-ci}
target=$cache/target-${RUNNER_NAME:?}
cargo_home=$cache/cargo-home
mkdir -p "$target" "$cargo_home"

# Rebuilt when ci/Dockerfile changes, and once a week to pick up a new
# stable Rust and Debian updates.
tag=jellyfin-rs-ci:$(sha256sum "$here/Dockerfile" | cut -c1-12)-$(date -u +%G-%V)
if ! docker image inspect "$tag" >/dev/null 2>&1; then
    echo "Building $tag"
    docker build --pull -q -t "$tag" "$here" >/dev/null
fi

exec docker run --rm --init --network host \
    -u "$(id -u):$(id -g)" \
    -v "$GITHUB_WORKSPACE:$GITHUB_WORKSPACE" -w "$PWD" \
    -v "${RUNNER_TEMP:?}:$RUNNER_TEMP" \
    -v "$target:/ci/target" -v "$cargo_home:/ci/cargo-home" \
    -e HOME=/tmp \
    -e CARGO_HOME=/ci/cargo-home -e CARGO_TARGET_DIR=/ci/target \
    -e PATH=/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin \
    -e CARGO_INCREMENTAL=1 \
    -e CARGO_TERM_COLOR -e CARGO_PROFILE_DEV_DEBUG -e JF_COMPAT_REPORT \
    "$tag" "$@"
