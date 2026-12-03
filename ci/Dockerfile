# The toolchain image the self-hosted runners run cargo in, so the hosts
# need nothing but Docker: Rust (Debian trixie, like the server image),
# clippy, rustfmt, cargo-nextest, and ffmpeg for the media tests.
# Built on each runner by ci/in-ci-image.sh and refreshed weekly.
FROM rust:1-trixie
RUN apt-get update \
 && apt-get install -y --no-install-recommends ffmpeg \
 && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt
RUN curl -LsSf https://get.nexte.st/latest/linux | tar zxf - -C /usr/local/cargo/bin
