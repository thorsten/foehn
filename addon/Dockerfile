# The release binaries of Föhn are linked statically, so the image only adds what
# run.sh needs. The Supervisor passes BUILD_ARCH and BUILD_VERSION (the version in
# config.yaml); a plain `docker build --build-arg BUILD_VERSION=0.3.3 .` works too.
FROM alpine:3.22

ARG BUILD_ARCH
ARG BUILD_VERSION
ARG TARGETARCH

RUN apk add --no-cache curl jq

RUN set -eu; \
    case "${BUILD_ARCH:-$TARGETARCH}" in \
        aarch64|arm64) target=aarch64-unknown-linux-musl ;; \
        amd64) target=x86_64-unknown-linux-musl ;; \
        *) echo "unsupported architecture: ${BUILD_ARCH:-$TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    name="foehn-v${BUILD_VERSION}-${target}"; \
    curl -fsSL "https://github.com/thorsten/foehn/releases/download/v${BUILD_VERSION}/${name}.tar.gz" \
        | tar xz -C /tmp; \
    install -m 755 "/tmp/${name}/foehn" /usr/local/bin/foehn; \
    rm -rf "/tmp/${name}"

COPY run.sh /run.sh
RUN chmod 755 /run.sh

CMD ["/run.sh"]
