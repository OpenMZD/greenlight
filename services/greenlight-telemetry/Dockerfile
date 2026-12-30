# SPDX-License-Identifier: GPL-3.0-or-later
# syntax=docker/dockerfile:1

FROM rust:1.100.1-alpine AS builder
WORKDIR /build

# Copy manifests and source for a reproducible --locked static musl build on amd64 and arm64.
COPY Cargo.toml Cargo.lock ./
COPY src ./src

# Passing an explicit --target ensures Cargo applies +crt-static strictly to the final
# binary while keeping host proc-macro compilation (serde_derive, tokio-macros) intact.
RUN set -eu; \
    TRIPLE="$(rustc -vV | awk '/^host:/ { print $2 }')"; \
    RUSTFLAGS="-C target-feature=+crt-static" \
      cargo build --release --locked --target "${TRIPLE}" --bin greenlight-telemetry; \
    cp "target/${TRIPLE}/release/greenlight-telemetry" /build/greenlight-telemetry; \
    chmod 0555 /build/greenlight-telemetry; \
    if ldd /build/greenlight-telemetry 2>&1 | grep -Eq '=> /'; then \
      echo "ERROR: expected fully static binary" >&2; \
      ldd /build/greenlight-telemetry >&2; \
      exit 1; \
    fi

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=builder /build/greenlight-telemetry /usr/local/bin/greenlight-telemetry

EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/greenlight-telemetry"]
