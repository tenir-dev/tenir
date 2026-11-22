# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# An OpenAI-compatible stand-in for a model, for Tenir's suite. See
# standin.py.
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

RUN apk add --no-cache python3 \
    && adduser -D -u 10001 standin

COPY standin.py /usr/local/lib/standin.py

USER 10001
EXPOSE 8443
ENTRYPOINT ["python3", "/usr/local/lib/standin.py"]
