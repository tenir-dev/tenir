# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Agent Substrate's installer for a Job: ate-setup and kubectl-ate built from
# one release tag, with that release's go.mod and manifests/ at /substrate,
# where ate-setup finds them by walking up to go.mod. Upstream publishes no
# installer image. The build context is this directory, and the release's
# source is the named context `substrate`.
FROM --platform=$BUILDPLATFORM golang:1.27.3-alpine@sha256:fa3d596898d9f126af7c01d14ee7597bab3f39cccf392ef36b69fe77cd681f18 AS build
ARG TARGETOS
ARG TARGETARCH
ENV CGO_ENABLED=0 GOTOOLCHAIN=local
WORKDIR /src
COPY --from=substrate . .
RUN GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/ate-setup ./cmd/ate-setup \
 && GOOS=${TARGETOS} GOARCH=${TARGETARCH} go build -trimpath -ldflags="-s -w" -o /out/kubectl-ate ./cmd/kubectl-ate

FROM alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf
COPY --from=build /out/ate-setup /out/kubectl-ate /usr/local/bin/
COPY --from=build /src/go.mod /substrate/go.mod
COPY --from=build /src/manifests /substrate/manifests
COPY --from=build /src/LICENSE /usr/local/share/licenses/agent-substrate/LICENSE
COPY docker in-cluster tenir-access-policy /usr/local/bin/
WORKDIR /substrate
ENTRYPOINT ["/usr/local/bin/in-cluster"]
