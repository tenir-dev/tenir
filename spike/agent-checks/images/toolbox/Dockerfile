# The toolbox pod of the cluster checks: kubectl-ate, curl with the router's
# client certificate, and small Python helpers. glibc, so that the binaries
# the runner builds run in it unchanged.
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl jq python3 python3-jwt python3-cryptography \
      ca-certificates openssl procps dnsutils netcat-openbsd iproute2 coreutils bash \
 && rm -rf /var/lib/apt/lists/*
COPY bin/ /usr/local/bin/
COPY tools/ /opt/spike/
RUN chmod +x /usr/local/bin/* /opt/spike/*
CMD ["sleep", "infinity"]
