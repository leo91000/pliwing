FROM rust:1-alpine@sha256:1906bb6dd3d6de828a5b0707f06fb35c1f1de4e79c3bceb0193df54e7caa6d32 AS build
RUN apk add --no-cache cmake make g++ perl
WORKDIR /work
COPY rust-toolchain.toml .
RUN rustc --version
COPY Cargo.toml Cargo.lock ./
COPY src src
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/target \
    cargo build --locked --release && cp target/release/pliwing /pliwing

FROM scratch
LABEL org.opencontainers.image.source="https://github.com/leo91000/pliwing" \
      org.opencontainers.image.description="Pliwing email MCP server"
COPY --from=build /pliwing /pliwing
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/pliwing"]
CMD ["http"]
