# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# llm-d's inference simulator, for the place of the model server in the
# suite's scenarios of models. KServe's preset starts the server through bash,
# with grep, sort, awk and sleep, which the simulator's own image does not
# have. The script vllm takes the server's command line.
FROM ghcr.io/llm-d/llm-d-inference-sim:v1.1.0@sha256:d7d53cae99338eee030d79dd511ad1874916e0700d14b9860c39c7dfe7c7f617 AS simulator

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

COPY --from=simulator /app/llm-d-inference-sim /app/llm-d-inference-sim
# The file is executable here, and COPY keeps its mode.
COPY vllm /usr/local/bin/vllm

# The image it stands in for, which its log names.
ARG SERVER
ENV STANDS_IN_FOR=${SERVER}

USER 65532:65532
