# syntax=docker/dockerfile:1
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The live indexer image (front.dockerfile's output) with one program replaced: quip-dashboard
# built from QUI-2844 (feature/qui-2844, commit b404396, merge request !74). It moves to the
# next bootnode while running. Everything else, the front included, is the live image's.
#
# Drop this file once an upstream release has QUI-2844: rebuild Dockerfile and front.dockerfile
# on that release instead.
#
# Build the program from a clean checkout of b404396, then this layer from an empty context:
#   docker build --platform linux/amd64 --provenance=false --sbom=false --target rust \
#     -f deploy/Dockerfile -t local/indexer-rust:b404396 <checkout of b404396>
#   BUILDX_BUILDER=default docker build --platform linux/amd64 --provenance=false --sbom=false \
#     -f deploy/flux/failover.dockerfile -t <registry>:v0.2.3-failover-b404396-front-b61bdee <empty dir>
ARG LIVE_IMAGE=registry.gitlab.com/quip.network/dashboard.quip.network:v0.2.3-cacerts-385eef3-front-b61bdee@sha256:51ac21b8778352fdfda8d29424bd8090e12ca75bf2af0e0309f4918a0654d565
ARG RUST_IMAGE=local/indexer-rust:b404396
FROM ${RUST_IMAGE} AS rust

FROM ${LIVE_IMAGE}
COPY --from=rust /out/bin/quip-dashboard /usr/local/bin/quip-dashboard
# Run it once, so a program that can't start here fails the build.
RUN /usr/local/bin/quip-dashboard --help >/dev/null
LABEL org.opencontainers.image.revision="b404396"
