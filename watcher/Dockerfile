# The watcher, in one container.

# Build: the crate as it is, then carry only the binary and the certificates into the final image.
# The box it lands on has nothing on it but Docker, so everything the daemon needs is copied in.
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home watcher \
    && mkdir -p /data && chown watcher:watcher /data
COPY --from=build /src/target/release/svechka-watcher /usr/local/bin/svechka-watcher
USER watcher
VOLUME ["/data"]
EXPOSE 8080
# The container is healthy when its environment is complete and its settings parse: a watcher whose
# key or token is missing would run and do nothing, which is the failure worth catching early.
HEALTHCHECK --interval=30s --timeout=5s --retries=3 \
    CMD ["/usr/local/bin/svechka-watcher", "--check"]
ENTRYPOINT ["/usr/local/bin/svechka-watcher"]
