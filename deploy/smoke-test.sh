#!/usr/bin/env bash
# Smoke-test a built jellyfin-rs image without a GPU: the bundled tools are
# present, the server starts as the unprivileged user, Docker's HEALTHCHECK
# goes healthy and the API answers.
#
#   deploy/smoke-test.sh jellyfin-rs:ci
set -euo pipefail

image=${1:?usage: smoke-test.sh IMAGE}
name=jellyfin-rs-smoke-$$

cleanup() {
    if [[ -n "${failed:-}" ]]; then
        echo "--- container log"
        docker logs "$name" 2>&1 | tail -50 || true
    fi
    docker rm -f -v "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT
fail() { failed=1; echo "FAIL: $*" >&2; exit 1; }
run() { docker run --rm --entrypoint "$1" "$image" "${@:2}"; }

echo "--- bundled tools"
run /usr/lib/jellyfin-ffmpeg/ffmpeg -hide_banner -version | head -1
run /usr/lib/jellyfin-ffmpeg/ffprobe -hide_banner -version | head -1
hwaccels=$(run /usr/lib/jellyfin-ffmpeg/ffmpeg -hide_banner -hwaccels)
for accel in vaapi qsv opencl; do
    grep -qx "$accel" <<<"$hwaccels" || fail "ffmpeg lacks hwaccel $accel"
done
run /bin/sh -c 'ls /usr/lib/jellyfin-ffmpeg/lib/dri/iHD_drv_video.so' \
    || fail "jellyfin-ffmpeg's iHD VAAPI driver is missing"
run /bin/sh -c 'cat /etc/OpenCL/vendors/intel.icd' \
    || fail "Intel OpenCL ICD is missing"
run /bin/sh -c 'test -f /usr/share/jellyfin/web/index.html' \
    || fail "jellyfin-web is missing"
[[ $(run /usr/bin/id -u) != 0 ]] || fail "image runs as root"

echo "--- server"
# A free host port, so several smoke tests can share a Docker host.
docker run -d --name "$name" -p "127.0.0.1::8096" \
    --health-interval=2s --health-start-period=60s "$image" >/dev/null
port=$(docker port "$name" 8096/tcp | head -1 | sed 's/.*://')
for _ in $(seq 60); do
    status=$(docker inspect -f '{{.State.Health.Status}}' "$name")
    [[ $status == healthy ]] && break
    [[ $(docker inspect -f '{{.State.Running}}' "$name") == true ]] \
        || fail "container exited"
    sleep 2
done
[[ $status == healthy ]] || fail "container is $status, not healthy"

body=$(curl -fsS "http://127.0.0.1:$port/health")
[[ $body == Healthy ]] || fail "/health answered $body"
curl -fsS "http://127.0.0.1:$port/System/Info/Public" | grep -q '"ProductName"' \
    || fail "/System/Info/Public did not answer"
curl -fsS -o /dev/null "http://127.0.0.1:$port/web/index.html" \
    || fail "web client not served"

echo "OK: $image"
