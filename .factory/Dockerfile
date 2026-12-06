# What Hermes needs on top of the factory's Rust image: the libraries its crates link against.
FROM rockstar-dev/sandbox-rust:local
RUN apt-get update \
    && apt-get install -y --no-install-recommends libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libsoup-3.0-dev libsecret-1-dev \
    && rm -rf /var/lib/apt/lists/*
# The mutation check: breaks changed lines to see whether a test notices.
RUN cargo install --root /usr/local --locked cargo-mutants
# One compiler at a time: two do not fit in the 2 GB of a sandbox when one of them builds gtk4.
ENV CARGO_BUILD_JOBS=1
