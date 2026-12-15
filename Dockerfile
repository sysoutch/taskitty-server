FROM node:22-bookworm-slim AS web-build
WORKDIR /web
COPY web ./
RUN npm ci --ignore-scripts
RUN npm run build

# Must stay at or above the MSRV of the crates in Cargo.lock (the AWS SDK
# stack needs rustc >= 1.94.1) and in step with the local dev toolchain, so a
# lock file that builds locally also builds here.
FROM rust:1.100-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock* ./
COPY src ./src
# sqlx::migrate! resolves this directory while compiling, not only at runtime.
COPY migrations ./migrations
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home app
COPY --from=build /app/target/release/global-data-service /usr/local/bin/global-data-service
COPY --from=web-build /web/dist /usr/local/share/global-data-service/web
USER app
ENV RUST_LOG=global_data_service=info
EXPOSE 8080
CMD ["/usr/local/bin/global-data-service"]
