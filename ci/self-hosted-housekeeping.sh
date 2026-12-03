#!/usr/bin/env bash
# Keeps the self-hosted runners' caches from filling the disk. Runs at the
# end of jobs; cheap when there is nothing to do.
set -uo pipefail

cache=${JF_CI_CACHE:-$HOME/.cache/jellyfin-rs-ci}
max_target_gb=${JF_CI_MAX_TARGET_GB:-40}

if [ -d "$cache/target" ]; then
    gb=$(( $(du -sk "$cache/target" | cut -f1) / 1024 / 1024 ))
    if [ "$gb" -gt "$max_target_gb" ]; then
        echo "target dir is ${gb} GB (> ${max_target_gb}); clearing it"
        rm -rf "$cache/target"
    fi
fi

if [ "${1:-}" = docker ]; then
    # Images and BuildKit cache nothing has used for a week.
    docker image prune -f --filter "until=168h" >/dev/null || true
    docker builder prune -f --filter "until=168h" >/dev/null || true
fi
