#!/usr/bin/env bash
# Per-job setup on the self-hosted runners (birchbay, whatcom): persistent
# cargo target dir, and a check that ffmpeg is installed. On GitHub's runners the
# workflows use Swatinem/rust-cache and apt-get instead.
set -euo pipefail

cache=${JF_CI_CACHE:-$HOME/.cache/jellyfin-rs-ci}
mkdir -p "$cache"

# One target dir per runner, shared by all branches and jobs that runner
# takes: a runner runs one job at a time, so no other job can rebuild or
# delete a binary between this job's build and its use of it (cargo's lock
# only covers the build itself). Fingerprints decide what to rebuild.
# Incremental builds stay on (they're off on GitHub's runners, where nothing
# survives the job).
echo "CARGO_TARGET_DIR=$cache/target-${RUNNER_NAME:?}" >> "$GITHUB_ENV"
echo "CARGO_INCREMENTAL=1" >> "$GITHUB_ENV"

# The media tests need ffmpeg and ffprobe from the host (the runner user
# has no sudo, so they are installed once by hand).
for tool in ffmpeg ffprobe; do
    if ! command -v "$tool" >/dev/null; then
        echo "::error::$tool is not installed on $(hostname). Run: sudo apt install ffmpeg"
        exit 1
    fi
done
