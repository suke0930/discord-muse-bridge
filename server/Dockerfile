FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
ARG BINARY_ARCH=x86_64
COPY --chmod=0555 muse-bridge-server-linux-${BINARY_ARCH} /usr/local/bin/muse-bridge-server
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/muse-bridge-server"]
CMD ["--config", "/seat/config.toml"]
