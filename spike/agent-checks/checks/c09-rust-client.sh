#!/usr/bin/env bash
# C9: can a Rust client of ateapi.proto call the control API over TLS with a
# service account token?
source "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
step "C9: the client's own build"
ls -l "${SPIKE}/c9-client/target/release/c9-client" 2>&1 | tee -a "${CHECK_LOG}"
run tb ls -l /usr/local/bin/c9-client
step "C9: a token for an account that holds no role"
viewer_token=$(kubectl -n spike create token viewer --audience api.ate-system.svc --duration 1h)
printf '%s' "${viewer_token}" | put /dev/stdin /tmp/viewer.token
step "C9: the calls, as the toolbox account (a global owner)"
tb c9-client api.ate-system.svc:443 /var/run/ate/ca.crt /var/run/ate/token "${SAMPLE}" /tmp/viewer.token 2>&1 | tee -a "${CHECK_LOG}"
rc=${PIPESTATUS[0]}
result "C9 client exit code ${rc}"
log "the same service account token, decoded"
tb sh -c 'cut -d. -f2 /var/run/ate/token | tr "_-" "/+" | base64 -d 2>/dev/null | jq -c "{iss, sub, aud}"' 2>&1 | tee -a "${CHECK_LOG}"
snapshot_cluster c09
