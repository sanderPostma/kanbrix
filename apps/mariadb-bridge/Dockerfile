FROM rust:1.94.0-alpine AS builder
RUN apk add --no-cache musl-dev pkgconfig openssl-dev
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
RUN cargo build --release

FROM alpine:3.24
RUN apk add --no-cache ca-certificates tzdata
COPY --from=builder /app/target/release/kanbrix-mariadb-bridge /usr/local/bin/kanbrix-mariadb-bridge
ENV BRIDGE_LISTEN_ADDR=0.0.0.0:5433
EXPOSE 5433
CMD ["/usr/local/bin/kanbrix-mariadb-bridge"]
