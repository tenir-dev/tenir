# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# AX's Dockerfile.task-runner at the pinned commit, with its base pinned by
# digest and AX's licence in the image. AX runs it for a task that names no
# image of its own.
FROM python:3.12-slim@sha256:5e2bdb1b0d542d5039cffb8181c65930093949194a65c365dfb1b0fe13a4fa5b

RUN apt-get update && apt-get install -y --no-install-recommends \
    git \
    curl \
    ca-certificates \
    openssh-client \
    procps \
    bash \
    && rm -rf /var/lib/apt/lists/*

ARG TARGETARCH
COPY bin/linux_${TARGETARCH}/ax-task-runner /usr/local/bin/ax-task-runner
COPY LICENSE /usr/local/share/licenses/ax/LICENSE

ENTRYPOINT ["/usr/local/bin/ax-task-runner"]
