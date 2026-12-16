# Build bitcoind and bitcoin-cli from the frozen checkout with upstream's CMake
# build: wallet and ZMQ on; GUI, tests, bench, fuzz, IPC and the extra tools off.
# Linked against Debian's shared libraries, unlike upstream's static depends build.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS build
# libevent: 30.x and 31.x require it; newer releases ignore it. git: development
# builds name their commit in the version string. No Python: upstream's build
# only uses it for the tests, which are off.
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential cmake pkgconf git ca-certificates \
        libboost-dev libevent-dev libsqlite3-dev libzmq3-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# Proofstorm passes the frozen commit as a build argument: a source's
# .dockerignore may leave .git out of the build context.
ARG PROOFSTORM_COMMIT
RUN test -n "$PROOFSTORM_COMMIT" \
    && cmake -B build -DCMAKE_BUILD_TYPE=Release \
        -DBUILD_DAEMON=ON -DBUILD_CLI=ON -DENABLE_WALLET=ON -DWITH_ZMQ=ON \
        -DBUILD_GUI=OFF -DBUILD_TESTS=OFF -DBUILD_BENCH=OFF -DBUILD_FUZZ_BINARY=OFF \
        -DBUILD_TX=OFF -DBUILD_UTIL=OFF -DBUILD_WALLET_TOOL=OFF -DBUILD_BITCOIN_BIN=OFF \
        -DENABLE_IPC=OFF \
    && cmake --build build --target bitcoind bitcoin-cli -j 2 \
    && install -D -m 0755 build/bin/bitcoind build/bin/bitcoin-cli -t /out/bin/ \
    && install -d /out/share && printf '%s\n' "$PROOFSTORM_COMMIT" > /out/share/bitcoin-core-revision

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && apt-get install -y --no-install-recommends \
        libevent-2.1-7t64 libevent-extra-2.1-7t64 libevent-pthreads-2.1-7t64 \
        libsqlite3-0 libzmq5 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /out/bin/ /usr/local/bin/
# Release-branch sources report only the release version, so the image also
# records the commit it was built from.
COPY --from=build /out/share/ /usr/local/share/
RUN install -d -o 1000 -g 1000 /home/bitcoin/.bitcoin
ENV HOME=/home/bitcoin
USER 1000:1000
RUN bitcoind --version && bitcoin-cli --version && cat /usr/local/share/bitcoin-core-revision
ENTRYPOINT ["bitcoind"]
