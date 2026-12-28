# Build lnd and lncli from the frozen checkout with upstream's release-install
# target: static (CGO off), trimmed, with upstream's release build tags.
# Go follows the source: it uses the Makefile's GO_VERSION, which upstream
# releases with, or a newer version when go.mod requires one, downloading any
# but this image's 1.23.12. Without a plain version number there, go.mod decides.
FROM golang:1.23.12-alpine@sha256:383395b794dffa5b53012a212365d40c8e37109a626ca30d6151c8348d380b5f AS build
RUN apk add --no-cache bash git make
WORKDIR /src
COPY . .
# The Makefile names the commit with git describe --tags, and the frozen
# checkout has no tags, so pass the commit in. Proofstorm passes it as a build
# argument: a source's .dockerignore may leave .git out of the build context.
# -p=4 matches the profile's CPU limit: left alone, Go runs one job per host
# core, which a large host cannot fit in the build's CPU and memory limits.
ARG PROOFSTORM_COMMIT
RUN test -n "$PROOFSTORM_COMMIT" \
    && version=$(sed -n 's/^GO_VERSION[[:space:]]*[:?]\{0,1\}=[[:space:]]*\([^[:space:]#]*\).*/\1/p' Makefile | head -n 1) \
    && case "$version" in ''|*[!0-9.]*) toolchain=auto ;; *) toolchain="go$version+auto" ;; esac \
    && GOFLAGS=-p=4 GOTOOLCHAIN="$toolchain" make release-install COMMIT="$PROOFSTORM_COMMIT"

FROM alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
# The packages upstream's release image carries, for tools run inside the pod.
RUN apk add --no-cache bash jq ca-certificates gnupg wget
COPY --from=build /go/bin/lnd /go/bin/lncli /bin/
RUN install -d -o 1000 -g 1000 /home/lnd/.lnd
ENV HOME=/home/lnd
USER 1000:1000
RUN lnd --version && lncli --version
ENTRYPOINT ["lnd"]
