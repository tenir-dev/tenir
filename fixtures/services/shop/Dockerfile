# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A sample service: the checkout of a shop, or its cart. One static binary, the
# certificates it checks a host by, and nothing else. See the README.
FROM golang:1.26.4-alpine@sha256:3ad57304ad93bbec8548a0437ad9e06a455660655d9af011d58b993f6f615648 AS build
WORKDIR /src
COPY go.mod *.go ./
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w" -o /shop .

FROM scratch
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /shop /shop

# The version that every answer names. Another one makes another image of the
# same source.
ARG VERSION=1.0
ENV VERSION=${VERSION}
LABEL org.opencontainers.image.version="${VERSION}"

# What Tenir is to read of the image once it runs services: the port, the ready
# path in the health check, and what shows that the checkout works. An order is
# to be paid only in a proof.
EXPOSE 8080
HEALTHCHECK --interval=5s --timeout=3s --start-period=5s CMD ["/shop", "healthcheck", "http://localhost:8080/healthz"]
LABEL dev.tenir.scenario.browse='{ goal: "The shop shows its goods", request: { path: /browse }, check: { answer: { status: 200, body: "goods" } } }'
LABEL dev.tenir.scenario.pay='{ goal: "A paid order answers with its receipt", during: proof, request: { method: POST, path: /pay, body: "{\"order\": \"test-0001\"}" }, check: { answer: { status: 200, body: "\"paid\": *true" } } }'
LABEL dev.tenir.pass="4 of 5"

# A number, so that a cluster can tell that it is not root.
USER 10001:10001
ENTRYPOINT ["/shop"]
