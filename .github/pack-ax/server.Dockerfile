# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# AX's Dockerfile.server at the pinned commit, with its base pinned by digest
# and AX's licence in the image. The context is AX's checkout with the
# binaries in bin/linux_<arch>/.
FROM alpine:3.21@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab

RUN apk add --no-cache ca-certificates

ARG TARGETARCH
COPY bin/linux_${TARGETARCH}/ax-server /usr/local/bin/ax-server
COPY LICENSE /usr/local/share/licenses/ax/LICENSE

ENTRYPOINT ["/usr/local/bin/ax-server"]
