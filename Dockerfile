# syntax=docker/dockerfile:1

# jellyfin-rs for kenmore: Debian trixie, jellyfin-ffmpeg (with its bundled
# Intel iHD VAAPI driver and libvpl for QSV) and Intel's OpenCL runtime for
# tonemap_opencl on the Arc A380 (DG2).

# The official Jellyfin web client, served unmodified. Pin it to the API
# version jellyfin-rs reports (jf_core::COMPAT_API_VERSION).
ARG JELLYFIN_WEB_IMAGE=jellyfin/jellyfin:10.11.5
ARG RUST_IMAGE=rust:1-trixie

# jellyfin-ffmpeg major version; jellyfin-ffmpeg7 is the fallback.
ARG FFMPEG_PACKAGE=jellyfin-ffmpeg8

# Intel compute runtime for OpenCL on Gen12+ (Arc). Same pins as upstream
# Jellyfin's image: https://github.com/intel/compute-runtime/releases
ARG GMMLIB_VER=22.10.0
ARG IGC2_VER=2.41.5
ARG IGC2_BUILD=22716
ARG NEO_VER=26.35.39758.10

# OpenVINO runtime for audio analysis on the Arc A380 (jf-embed), taken from
# its Python wheel: only the C API, the ONNX/IR readers and the CPU/GPU
# plugins are kept (~150 MB).
ARG OPENVINO_VERSION=2026.5.0

FROM ${JELLYFIN_WEB_IMAGE} AS web

FROM python:3.12-slim-trixie AS openvino
ARG OPENVINO_VERSION
RUN pip download --quiet --no-deps --only-binary=:all: "openvino==${OPENVINO_VERSION}" -d /wheel \
 && python -m zipfile -e /wheel/openvino-*.whl /wheel/x \
 && mkdir -p /opt/openvino/runtime/lib/intel64 \
 && cd /wheel/x/openvino/libs \
 && cp -a libopenvino.so.* libopenvino_c.so.* libopenvino_onnx_frontend.so.* \
          libopenvino_ir_frontend.so.* libopenvino_intel_cpu_plugin.so \
          libopenvino_intel_gpu_plugin.so libopenvino_auto_plugin.so \
          libopenvino_auto_batch_plugin.so libopenvino_hetero_plugin.so \
          libtbb*.so.* libhwloc.so.* cache.json \
          /opt/openvino/runtime/lib/intel64/ \
 && cd /opt/openvino/runtime/lib/intel64 \
 && ln -s libopenvino_c.so.* libopenvino_c.so \
 && ln -s libopenvino.so.[0-9]* libopenvino.so

# ---- build -----------------------------------------------------------------
# Cache mounts keep the cargo registry and target dir between builds on the
# same Docker host (a developer machine, or the self-hosted CI runners), so
# only changed crates recompile. `sharing=locked` makes concurrent builds
# take turns, so one never copies out a binary another just overwrote.
FROM ${RUST_IMAGE} AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=jellyfin-rs-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=jellyfin-rs-target,target=/src/target,sharing=locked \
    cargo build --release --locked --bin jellyfin-rs \
 && cp target/release/jellyfin-rs /jellyfin-rs

# The binary the image ships. On GitHub's runners CI replaces this stage
# with a binary built on the runner with cached dependencies
# (`--build-context binary=dist`), so the build stage is skipped there.
FROM scratch AS binary
COPY --from=build /jellyfin-rs /jellyfin-rs

# ---- runtime ---------------------------------------------------------------
FROM debian:trixie-slim

ARG FFMPEG_PACKAGE
ARG GMMLIB_VER
ARG IGC2_VER
ARG IGC2_BUILD
ARG NEO_VER

ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && mkdir -p /etc/apt/keyrings \
 && curl -fsSL https://repo.jellyfin.org/jellyfin_team.gpg.key \
      | gpg --dearmor -o /etc/apt/keyrings/jellyfin.gpg \
 && printf 'Types: deb\nURIs: https://repo.jellyfin.org/debian\nSuites: trixie\nComponents: main\nArchitectures: amd64\nSigned-By: /etc/apt/keyrings/jellyfin.gpg\n' \
      > /etc/apt/sources.list.d/jellyfin.sources \
 && apt-get update \
 && apt-get install -y --no-install-recommends \
      ${FFMPEG_PACKAGE} \
      libfontconfig1 fonts-dejavu-core \
      tzdata \
 && mkdir /tmp/intel && cd /tmp/intel \
 && curl -fsSLO https://github.com/intel/compute-runtime/releases/download/${NEO_VER}/libigdgmm12_${GMMLIB_VER}_amd64.deb \
 && curl -fsSLO https://github.com/intel/intel-graphics-compiler/releases/download/v${IGC2_VER}/intel-igc-core-2_${IGC2_VER}+${IGC2_BUILD}_amd64.deb \
 && curl -fsSLO https://github.com/intel/intel-graphics-compiler/releases/download/v${IGC2_VER}/intel-igc-opencl-2_${IGC2_VER}+${IGC2_BUILD}_amd64.deb \
 && curl -fsSLO https://github.com/intel/compute-runtime/releases/download/${NEO_VER}/intel-opencl-icd_${NEO_VER}-0_amd64.deb \
 && apt-get install -y --no-install-recommends ./*.deb \
 && cd / && rm -rf /tmp/intel \
 && apt-get purge -y curl gnupg && apt-get autoremove -y \
 && rm -rf /var/lib/apt/lists/* /var/cache/apt/archives/*

# An unprivileged user. Compose overrides uid/gid with `user:` to match the
# owner of the data dirs on the host, and adds the host's render gid.
RUN groupadd --system --gid 1000 jellyfin \
 && useradd --system --uid 1000 --gid jellyfin --home-dir /data --shell /usr/sbin/nologin jellyfin \
 && mkdir -p /data /cache \
 && chown jellyfin:jellyfin /data /cache

COPY --from=web /jellyfin/jellyfin-web /usr/share/jellyfin/web
COPY --from=openvino /opt/openvino /opt/openvino
COPY --from=binary /jellyfin-rs /usr/local/bin/jellyfin-rs
COPY deploy/config.toml /etc/jellyfin-rs/config.toml

ENV JELLYFIN_RS_CONFIG=/etc/jellyfin-rs/config.toml \
    XDG_CACHE_HOME=/cache \
    OPENVINO_INSTALL_DIR=/opt/openvino \
    PATH=/usr/lib/jellyfin-ffmpeg:$PATH

USER jellyfin
VOLUME ["/data", "/cache"]
EXPOSE 8096
STOPSIGNAL SIGTERM
# Scans and probes can keep the first answer slow on a cold NVMe cache; the
# start period stops Docker marking the container unhealthy during startup.
HEALTHCHECK --interval=30s --timeout=10s --start-period=60s --retries=3 \
    CMD ["/usr/local/bin/jellyfin-rs", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/jellyfin-rs"]
CMD ["serve"]

ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.title="jellyfin-rs" \
      org.opencontainers.image.description="A Jellyfin-compatible media server in Rust" \
      org.opencontainers.image.source="https://github.com/skalthoff/superawesomeprojectthatissooooriginal" \
      org.opencontainers.image.licenses="GPL-2.0-only" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}"
