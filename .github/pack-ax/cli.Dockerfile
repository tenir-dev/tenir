# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# AX's CLI at the pinned commit, alone in an image, with AX's licence.
FROM scratch

ARG TARGETARCH
COPY bin/linux_${TARGETARCH}/ax /ax
COPY LICENSE /usr/local/share/licenses/ax/LICENSE

ENTRYPOINT ["/ax"]
