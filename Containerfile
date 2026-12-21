# The Open VSX registry interface, and the replay in the same image:
#   podman build -t registry-open-vsx .
#   podman run --rm registry-open-vsx                  # open-vsx listen
#   echo '{…}' | podman run --rm -i registry-open-vsx versions
#   podman run --rm --entrypoint open-vsx-replay registry-open-vsx
#
# Base images are pinned by the digest of their multi-arch index; change the
# tag and the digest together.

FROM docker.io/library/rust:1.97.1-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS build
WORKDIR /src
# The image's own toolchain is rust-toolchain.toml's; this skips rustup
# fetching the editor components that file also names.
ENV RUSTUP_TOOLCHAIN=1.97.1
COPY . .
RUN cargo build --release --locked \
    && mkdir -p /out \
    && cp target/release/open-vsx target/release/open-vsx-replay /out/

# Debian 12's glibc, as rust:*-bookworm builds against, and CA certificates.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f
COPY --from=build /out/ /usr/local/bin/
COPY fixtures /fixtures
ENV OPEN_VSX_FIXTURES=/fixtures
# Numeric, so Kubernetes can check runAsNonRoot.
USER 65532:65532
EXPOSE 8080
# A call's operation replaces `listen` (`podman run -i <image> lock`).
ENTRYPOINT ["/usr/local/bin/open-vsx"]
CMD ["listen"]
