# syntax=docker/dockerfile:1

# The official Jellyfin web client, served unmodified. Pin it to the API
# version jellyfin-rs reports (jf_core::COMPAT_API_VERSION).
ARG JELLYFIN_WEB_IMAGE=jellyfin/jellyfin:10.11.5

FROM ${JELLYFIN_WEB_IMAGE} AS web

FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked && cp target/release/jellyfin-rs /jellyfin-rs

FROM debian:trixie-slim
# jellyfin-ffmpeg from Jellyfin's own repository: the build upstream Jellyfin
# uses, with the Intel media driver for the Arc A380 (QSV/VAAPI).
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl gnupg \
 && mkdir -p /etc/apt/keyrings \
 && curl -fsSL https://repo.jellyfin.org/jellyfin_team.gpg.key \
      | gpg --dearmor -o /etc/apt/keyrings/jellyfin.gpg \
 && printf 'Types: deb\nURIs: https://repo.jellyfin.org/debian\nSuites: trixie\nComponents: main\nSigned-By: /etc/apt/keyrings/jellyfin.gpg\n' \
      > /etc/apt/sources.list.d/jellyfin.sources \
 && apt-get update \
 && apt-get install -y --no-install-recommends jellyfin-ffmpeg7 intel-media-va-driver \
 && apt-get purge -y curl gnupg && apt-get autoremove -y \
 && rm -rf /var/lib/apt/lists/*
COPY --from=web /jellyfin/jellyfin-web /usr/share/jellyfin/web
COPY --from=build /jellyfin-rs /usr/local/bin/jellyfin-rs
COPY deploy/config.toml /etc/jellyfin-rs/config.toml
ENV JELLYFIN_RS_CONFIG=/etc/jellyfin-rs/config.toml
VOLUME ["/data", "/cache"]
EXPOSE 8096
ENTRYPOINT ["/usr/local/bin/jellyfin-rs"]
