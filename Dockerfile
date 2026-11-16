FROM rust:1.89-slim-bookworm AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml ./
COPY Cargo.lock ./
COPY src ./src
COPY migrations ./migrations
COPY migrations_control ./migrations_control
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 && rm -rf /var/lib/apt/lists/* \
    && groupadd -r appuser && useradd -r -g appuser -s /sbin/nologin appuser
WORKDIR /app
COPY --from=builder /app/target/release/daylight-timesheet-api /usr/local/bin/daylight-timesheet-api
COPY migrations ./migrations
COPY migrations_control ./migrations_control
ENV RUST_LOG=info
EXPOSE 8000
USER appuser
CMD ["daylight-timesheet-api"]
