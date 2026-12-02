# Copyright The Tenir Authors
# SPDX-License-Identifier: Apache-2.0
# Tenir's sample agent without a model: it reads its goal, writes a result
# and exits. See the agent script.
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

# The file is executable here, and COPY keeps its mode.
COPY agent /usr/local/bin/agent

# The example Tenir drafts as the workload's scenario, and how many of its
# runs must pass.
LABEL dev.tenir.scenario.says-its-goal='{ goal: "Write the release notes", check: { output: "^The goal was: Write the release notes$" } }'
LABEL dev.tenir.pass="2 of 2"

ENTRYPOINT ["/usr/local/bin/agent"]
