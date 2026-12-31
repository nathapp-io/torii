FROM rust:1.101.0-bookworm@sha256:2c873f08f668851095c2df73442a1a3097ba696d5a3ad46b05b52b69cf6b2e19 AS build
WORKDIR /build
COPY . .
# The checkout is not in the build, so its commit is told; the README has the command.
ARG TORII_COMMIT
RUN cargo build --release --locked && mkdir /torii-state

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
ENV TORII_HOME=/var/lib/torii/home
COPY --from=build /build/target/release/torii /usr/local/bin/torii
COPY --from=build --chown=65532:65532 /torii-state /var/lib/torii
USER 65532:65532
VOLUME ["/var/lib/torii"]
EXPOSE 8060
ENTRYPOINT ["/usr/local/bin/torii"]
CMD ["serve"]
