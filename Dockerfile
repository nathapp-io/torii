FROM rust:1-bookworm AS build
WORKDIR /build
COPY . .
# The checkout is not in the build: `--build-arg TORII_COMMIT=$(git rev-parse --short=9 HEAD)`.
ARG TORII_COMMIT
RUN cargo build --release --locked && mkdir /torii-state

FROM gcr.io/distroless/cc-debian12:nonroot
ENV TORII_HOME=/var/lib/torii/home
COPY --from=build /build/target/release/torii /usr/local/bin/torii
COPY --from=build --chown=65532:65532 /torii-state /var/lib/torii
USER 65532:65532
VOLUME ["/var/lib/torii"]
EXPOSE 8060
ENTRYPOINT ["/usr/local/bin/torii"]
CMD ["serve"]
