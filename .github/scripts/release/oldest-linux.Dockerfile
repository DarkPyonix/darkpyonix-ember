# What the Linux programs of a release are compiled in (SPEC NFR-R3): the oldest supported Linux
# with the C compiler and libraries they need, and dpkg-dev (of build-essential) for the .deb. Rust comes from the machine (oldest-linux.sh).
FROM ubuntu:22.04
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl git perl pkg-config python3 \
        libx11-dev libxext-dev libgl1-mesa-dev libfontconfig1-dev libfreetype-dev \
        libwebkit2gtk-4.1-dev libgtk-3-dev \
    && rm -rf /var/lib/apt/lists/*
