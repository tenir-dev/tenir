#!/usr/bin/env bash
# Envoy loads the door's files: Agent Substrate's pinned image, the files laid
# out as the pod mounts them (a ConfigMap volume's ..data link), self-signed
# certificates in place of the signers', no cluster. Shows which resources
# Envoy accepts or rejects, that a request without a token is refused by the
# token filter, and that swapping the files reloads the routes.
set -uo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="${here}/../out-envoy"
mkdir -p "${out}"
exec > >(tee "${out}/envoy-smoke.log") 2>&1
IMAGE=ghcr.io/agent-substrate/substrate/envoy-dataplane:v1.0.1@sha256:6f59332e4e45da4b1600cf1f0c2104c595d875b661be86b4b8c5b16603ad8191
work="$(mktemp -d)"
for p in serving client; do
  mkdir -p "${work}/${p}"
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -keyout "${work}/${p}/key.pem" \
    -out "${work}/${p}/cert.pem" -subj /CN=door-test -days 1 -addext "subjectAltName=DNS:agents.tenir-door.svc" 2>/dev/null
  cat "${work}/${p}/key.pem" "${work}/${p}/cert.pem" >"${work}/${p}/credential-bundle.pem"
done
mkdir -p "${work}/servicedns-ca"
cp "${work}/serving/cert.pem" "${work}/servicedns-ca/trust-bundle.pem"
chmod -R a+rX "${work}"

# A ConfigMap volume: files are links through ..data to a versioned directory.
cm="${work}/etc-door"
mkdir -p "${cm}/..v1"
for f in bootstrap lds cds rds sds-serving sds-client; do cp "${here}/envoy/${f}.yaml" "${cm}/..v1/${f}.yaml"; done
ln -s ..v1 "${cm}/..data"
for f in bootstrap lds cds rds sds-serving sds-client; do ln -s "..data/${f}.yaml" "${cm}/${f}.yaml"; done
chmod -R a+rX "${cm}"

echo "== envoy version"
docker run --rm --entrypoint /usr/local/bin/envoy "${IMAGE}" --version

echo "== validate mode"
docker run --rm -v "${cm}:/etc/door:ro" -v "${work}/serving:/run/door/serving:ro" -v "${work}/client:/run/door/client:ro" \
  -v "${work}/servicedns-ca:/run/door/servicedns-ca:ro" --entrypoint /usr/local/bin/envoy "${IMAGE}" \
  --mode validate -c /etc/door/bootstrap.yaml --log-level info 2>&1 | tail -n 40

echo "== run"
docker run -d --name door-smoke --network host -v "${cm}:/etc/door:ro" -v "${work}/serving:/run/door/serving:ro" \
  -v "${work}/client:/run/door/client:ro" -v "${work}/servicedns-ca:/run/door/servicedns-ca:ro" \
  --entrypoint /usr/local/bin/envoy "${IMAGE}" -c /etc/door/bootstrap.yaml --log-level info \
  --component-log-level config:debug,jwt:debug,ext_authz:debug >/dev/null
sleep 8
docker logs door-smoke 2>&1 | tail -n 80
admin() { curl -s "http://127.0.0.1:9901$1"; }
echo "== listeners"; admin /listeners
echo "== stats"; admin /stats | grep -E 'update_(success|rejected|failure)|server.live|ssl.handshake|ssl.connection_error' | head -n 40
echo "== a request without a token"
curl -sk -o /dev/null -w 'status %{http_code}\n' https://127.0.0.1:8443/growth/release-helper/whoami
curl -sk -w '\nstatus %{http_code}\n' https://127.0.0.1:8443/growth/release-helper/whoami | head -n 3
echo "== a path with no route (the token filter comes first)"
curl -sk -w '\nstatus %{http_code}\n' https://127.0.0.1:8443/nowhere/ | head -n 3
echo "== the served certificate"
echo | openssl s_client -connect 127.0.0.1:8443 -servername agents.tenir-door.svc 2>/dev/null | openssl x509 -noout -subject -dates

echo "== swap the routes the way the kubelet swaps a ConfigMap volume"
before=$(admin /stats | grep -E 'rds.*update_success' | tr '\n' ' ')
mkdir -p "${cm}/..v2"
for f in bootstrap lds cds sds-serving sds-client; do cp "${here}/envoy/${f}.yaml" "${cm}/..v2/${f}.yaml"; done
cp "${here}/envoy/rds-more.yaml" "${cm}/..v2/rds.yaml"
chmod -R a+rX "${cm}"
ln -s ..v2 "${cm}/..data_tmp"
mv -T "${cm}/..data_tmp" "${cm}/..data"
sleep 6
echo "before: ${before}"
echo "after:  $(admin /stats | grep -E 'rds.*update_success' | tr '\n' ' ')"
admin /config_dump | jq -r '.configs[] | select(."@type" | test("RoutesConfigDump")) | .dynamic_route_configs[].route_config.virtual_hosts[].routes[].match.prefix' 2>/dev/null
echo "== server"
admin /server_info | jq -c '{version, state, uptime_all_epochs}'
docker logs door-smoke 2>&1 | grep -iE 'error|warn|reject|fail' | head -n 30
docker rm -f door-smoke >/dev/null
