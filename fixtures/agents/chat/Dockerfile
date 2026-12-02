# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Tenir's sample agent with a model: it asks an OpenAI-compatible chat
# endpoint, with the key the gateway injects. See the agent script. The
# suite builds it with MODEL_URL and MODEL_HOST set to the model stand-in.
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

RUN apk add --no-cache ca-certificates curl jq

ARG MODEL_URL=https://api.openai.com/v1
ARG MODEL_HOST=api.openai.com
ARG MODEL=gpt-4o-mini
RUN mkdir -p /etc/chat-agent \
    && printf '%s\n' "${MODEL_URL}" > /etc/chat-agent/url \
    && printf '%s\n' "${MODEL}" > /etc/chat-agent/model

# The file is executable here, and COPY keeps its mode.
COPY agent /usr/local/bin/agent

# What Tenir drafts from: the host it calls, whose credential the charter
# names, and the example it keeps passing.
LABEL dev.tenir.reach.hosts="${MODEL_HOST}"
LABEL dev.tenir.scenario.answers='{ goal: "Summarise the changes in one sentence", check: { exitCode: 0 } }'

ENTRYPOINT ["/usr/local/bin/agent"]
