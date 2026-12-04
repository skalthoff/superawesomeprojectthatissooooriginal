#!/usr/bin/env bash
# Keeps the self-hosted runners' caches from filling the disk. Runs at the
# end of jobs; cheap when there is nothing to do.
set -uo pipefail

cache=${JF_CI_CACHE:-$HOME/.cache/jellyfin-rs-ci}
max_target_gb=${JF_CI_MAX_TARGET_GB:-40}
# The size cap alone can't protect a host with less free space than the cap
# (whatcom had 33 GB free), so also clear when the disk runs low.
min_free_gb=${JF_CI_MIN_FREE_GB:-15}
# Under WSL (birchbay) the Linux disk is a VHDX file on Windows C:, which
# fills before the virtual disk does, and a full C: takes the distro
# offline. df inside WSL only sees the virtual disk, so also check C:.
host_disk=${JF_CI_HOST_DISK:-/mnt/c}

free_gb_of() { echo $(( $(df -Pk "$1" | awk 'NR==2 {print $4}') / 1024 / 1024 )); }

# Only this runner's own target dir: no other job uses it while this one
# runs (see in-ci-image.sh).
target=$cache/target-${RUNNER_NAME:?}
if [ -d "$target" ]; then
    gb=$(( $(du -sk "$target" | cut -f1) / 1024 / 1024 ))
    free_gb=$(free_gb_of "$cache")
    if [ -d "$host_disk" ]; then
        host_free_gb=$(free_gb_of "$host_disk")
        [ "$host_free_gb" -lt "$free_gb" ] && free_gb=$host_free_gb
    fi
    if [ "$gb" -gt "$max_target_gb" ]; then
        echo "target dir is ${gb} GB (> ${max_target_gb}); clearing it"
        rm -rf "$target"
    elif [ "$free_gb" -lt "$min_free_gb" ]; then
        echo "${free_gb} GB free (< ${min_free_gb}); clearing the ${gb} GB target dir"
        rm -rf "$target"
    fi
fi

if [ "${1:-}" = docker ]; then
    # Images and BuildKit cache nothing has used for a week.
    docker image prune -f --filter "until=168h" >/dev/null || true
    docker builder prune -f --filter "until=168h" >/dev/null || true
fi
