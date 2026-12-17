# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# A sample agent that serves HTTP on port 80 and keeps notes in /data: one
# static binary and nothing else. See the README.
FROM golang:1.26.4-alpine@sha256:3ad57304ad93bbec8548a0437ad9e06a455660655d9af011d58b993f6f615648 AS build
WORKDIR /src
COPY go.mod main.go ./
# A path whose request ends the process, for a test that needs an agent's
# process to die inside its sandbox. Empty, the image has no such path.
ARG EXIT_PATH=""
# A path the agent answers 503 on itself, for a test that records what the
# door's log carries for an agent's own 503. Empty, the image has no such
# path.
ARG ANSWER_503_PATH=""
# The prefix of a path that calls another agent through Tenir's door, for a
# test of one agent calling another. Empty, the image has no such path.
ARG CALL_PATH=""
RUN CGO_ENABLED=0 go build -trimpath -ldflags="-s -w -X main.exitPath=${EXIT_PATH} -X main.answer503Path=${ANSWER_503_PATH} -X main.callPath=${CALL_PATH}" -o /notes . \
    && mkdir /data

FROM scratch
COPY --from=build /notes /notes
COPY --from=build --chown=10001:10001 /data /data

# Tenir's inspection of an image reads these three to draft the agent's
# settings: the port, the kept directory and the ready path, which the
# health check carries as an HTTP address on this machine.
EXPOSE 80
VOLUME /data
HEALTHCHECK --interval=10s --timeout=3s --start-period=2s CMD ["/notes", "healthcheck", "http://localhost/healthz"]

USER 10001:10001
ENTRYPOINT ["/notes"]
