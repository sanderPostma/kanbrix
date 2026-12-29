FROM rust:1.94.0-alpine AS builder
RUN apk upgrade --no-cache && apk add --no-cache musl-dev pkgconfig openssl-dev
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
RUN cargo build --release

FROM alpine:3.24
RUN apk upgrade --no-cache && \
    apk add --no-cache ca-certificates tzdata 'libcrypto3>=3.5.9-r2' 'libssl3>=3.5.9-r2' 'busybox>=1.37.0-r35' 'busybox-binsh>=1.37.0-r35' 'ssl_client>=1.37.0-r35' && \
    addgroup -S kanbrix && adduser -S kanbrix -G kanbrix
COPY --from=builder /app/target/release/kanbrix-mariadb-bridge /usr/local/bin/kanbrix-mariadb-bridge
USER kanbrix
ENV BRIDGE_LISTEN_ADDR=0.0.0.0:5433
EXPOSE 5433
CMD ["/usr/local/bin/kanbrix-mariadb-bridge"]
