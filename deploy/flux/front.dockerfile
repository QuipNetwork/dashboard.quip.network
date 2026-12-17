# syntax=docker/dockerfile:1
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The live indexer image (deploy/flux/Dockerfile's output) plus flux-tls-front (embedded): TLS
# with post-quantum key exchange for indexer.aglais.quip.network on the app's own node,
# without Flux's load balancer.
#
# A thin layer on the exact image Flux runs, so the Flux update is soft: a new repotag, ports
# 443/80 added, two token settings. A new component would force a hard redeploy, and that
# wipes the 20 GB index on /data. The front runs its own nginx on 443/80 and forwards to Caddy
# on 127.0.0.1:20049 (QUIP_HOSTNAME is ":20049", so Caddy never takes 80/443). See
# flux-tls-front's README, "Inside an existing component".
#
# Rebuild this layer whenever the indexer image is rebuilt: bump APP_IMAGE to the new one.
#
# Build (amd64, like every Flux image), from an empty context:
#   BUILDX_BUILDER=default docker build --platform linux/amd64 --provenance=false --sbom=false \
#     -f deploy/flux/front.dockerfile -t <registry>:<image tag>-front <empty dir>
ARG FRONT_IMAGE=registry.gitlab.com/quip-infra/flux-tls-front:go1275-be78de4@sha256:6567a2a9a00db532b0f313a364660e9ea6f25f5b315368d2a44817d8ba8325c2
ARG APP_IMAGE=registry.gitlab.com/quip.network/dashboard.quip.network:v0.2.3-cacerts-385eef3@sha256:aa2d49572e7bb68952317df322513dc84c334761f13dc7cc2841b2e43b975ac6
FROM ${FRONT_IMAGE} AS front

FROM ${APP_IMAGE}
# Alpine's nginx for the front. The checks fail the build unless it is linked against
# OpenSSL 3.5 or newer (ML-KEM) and accepts `resolve` on an upstream server (1.27.3+).
# The last check: Alpine 3.24's nginx is at least 1.30.9-r0, the release with every 2026 fix in
# Alpine's security database (the 11-18 release, CVE-2026-132779 and the six 12-09 CVEs).
RUN apk add --no-cache nginx openssl curl bind-tools gettext-envsubst \
 && nginx -V 2>&1 | grep -Eq '^built with OpenSSL (3\.([5-9]|[1-9][0-9])|[4-9])\.' \
 && printf 'events {}\nhttp { resolver 127.0.0.11; upstream u { zone u 64k; server 127.0.0.1:1 resolve; } }\n' > /tmp/front-check.conf \
 && nginx -t -q -c /tmp/front-check.conf && rm /tmp/front-check.conf \
 && [ "$(apk version -t "$(apk list --installed nginx | cut -d' ' -f1 | sed 's/^nginx-//')" 1.30.9-r0)" != '<' ]
COPY --from=front /usr/local/bin/certifier /usr/local/bin/certifier
COPY --from=front /usr/local/lib/front/ /usr/local/lib/front/
COPY --from=front /etc/nginx/front-templates/ /etc/nginx/front-templates/
COPY --from=front /usr/local/bin/front-embedded /usr/local/bin/front-wrap /usr/local/bin/
# CERT_DIR sits inside the component's containerData (/data). The entrypoint chowns /data to
# the indexer's user, which the front (root) can still read and write.
ENV FRONT_NAME=indexer.aglais.quip.network \
    FRONT_UPSTREAM=127.0.0.1:20049 \
    FRONT_FDM_HOST=quipindexer.app.runonflux.io \
    CERT_DIR=/data/flux-tls-front \
    FDC_BASE=https://dns-controller.quip.network:8445 \
    CERTIFIER_HOSTNAME=certifier.quip.network:9443
EXPOSE 443 80
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/front-wrap", "/app/deploy/entrypoint.sh"]
