# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Agent Substrate's installer for a Job: ate-setup and kubectl-ate built from
# one release tag, with that release's go.mod and manifests/ at /substrate,
# where ate-setup finds them by walking up to go.mod. Upstream publishes no
# installer image. The build context is this directory, and the release's
# source is the named context `substrate`. Tenir patches the release's
# manifests (base.patch); see tenir-manifests for what the install's settings
# add to them.
FROM --platform=$BUILDPLATFORM golang:1.27.4-alpine@sha256:70bd7ddea8b6cbe5d6943cde279d6b67feb10cc924fb9100d1d8757c1575b280 AS build
ARG TARGETOS
ARG TARGETARCH
ENV CGO_ENABLED=0 GOTOOLCHAIN=local
WORKDIR /src
COPY --from=substrate . .
# Tenir's patch of the manifests, and the test that renders them: the build
# fails when the patch no longer applies or the manifests render otherwise.
COPY base.patch tenir-manifests /tenir/
COPY tenir_render_test.go cmd/ate-setup/internal/kustomize/
RUN apk add --no-cache patch \
 && patch -p1 --fuzz=0 --no-backup-if-mismatch < /tenir/base.patch \
 && TENIR_MANIFESTS=/tenir/tenir-manifests go test -count=1 -run '^TestTenir' ./cmd/ate-setup/internal/kustomize/ \
 && rm cmd/ate-setup/internal/kustomize/tenir_render_test.go
RUN GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/ate-setup ./cmd/ate-setup \
 && GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/kubectl-ate ./cmd/kubectl-ate

FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf
COPY --from=build /out/ate-setup /out/kubectl-ate /usr/local/bin/
COPY --from=build /src/go.mod /substrate/go.mod
COPY --from=build /src/manifests /substrate/manifests
COPY --from=build /src/LICENSE /usr/local/share/licenses/agent-substrate/LICENSE
COPY docker in-cluster tenir-access-policy tenir-manifests /usr/local/bin/
WORKDIR /substrate
ENTRYPOINT ["/usr/local/bin/in-cluster"]
