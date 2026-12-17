# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Tenir's sample task that calls an agent: one HTTPS request through Tenir's
# door, whose answer it prints. See the agent script. CALL_PATH names the
# agent and the path, as <team>/<agent>/<path>.
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

RUN apk add --no-cache ca-certificates curl

ARG CALL_PATH=growth/notes/whoami
RUN mkdir -p /etc/caller && printf '%s\n' "${CALL_PATH}" > /etc/caller/path

# The file is executable here, and COPY keeps its mode.
COPY agent /usr/local/bin/agent

# The example Tenir drafts as the task's scenario: the agent answered.
LABEL dev.tenir.scenario.calls-the-agent='{ goal: "Call the agent once", check: { exitCode: 0 } }'

ENTRYPOINT ["/usr/local/bin/agent"]
