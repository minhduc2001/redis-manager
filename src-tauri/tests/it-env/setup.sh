#!/usr/bin/env bash
# Disposable servers for the gated connection-layer integration tests
# (redis_client::tests::integration_*). Everything binds to 127.0.0.1,
# ports 6401-6432 / 2201-2202, containers named rm-senior-*.
# Usage: bash src-tauri/tests/it-env/setup.sh   (then paste the printed exports)
#        bash src-tauri/tests/it-env/teardown.sh
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="${RM_IT_DIR:-${TMPDIR:-/tmp}/rm-it-env}"
mkdir -p "$WORK/tls" "$WORK/keys"
# Docker Desktop on Windows needs C:/... paths for volumes.
winpath() { (cd "$1" && (pwd -W 2>/dev/null || pwd)); }
W="$(winpath "$WORK")"; H="$(winpath "$HERE")"
export MSYS_NO_PATHCONV=1

docker run --rm -v "$W/tls:/certs" -v "$H/gen-certs.sh:/gen.sh:ro" alpine:3.20 sh /gen.sh >/dev/null
docker run --rm -v "$W/keys:/keys" alpine:3.20 sh -c 'apk add --no-cache openssh-keygen >/dev/null && rm -f /keys/id_* &&
  ssh-keygen -q -t ed25519 -N "" -f /keys/id_ed25519 && ssh-keygen -q -t rsa -b 2048 -N keypass -f /keys/id_rsa && chmod 644 /keys/*'
docker build -q -t rm-senior-sshd:test "$H/sshd" >/dev/null

# TLS (6401) and mutual TLS (6402)
for spec in tls:6401:no mtls:6402:yes; do IFS=: read -r n p a <<<"$spec"
  docker run -d --name rm-senior-$n -p 127.0.0.1:$p:6379 -v "$W/tls:/certs:ro" redis:7-alpine redis-server --port 0 --tls-port 6379 \
    --tls-cert-file /certs/server.crt --tls-key-file /certs/server.key --tls-ca-cert-file /certs/ca.crt --tls-auth-clients $a --save "" >/dev/null
done
# Plain standalone (keys.rs integration test)
docker run -d --name rm-senior-plain -p 127.0.0.1:6403:6379 redis:7-alpine redis-server --save "" >/dev/null
# SSH: sshd (2201) + redis reachable only from the sshd's network
docker network create rm-senior-net >/dev/null
docker run -d --name rm-senior-ssh-redis --network rm-senior-net redis:7-alpine redis-server --save "" >/dev/null
# TLS redis behind the sshd (cert names: rm-senior-ssh-tls / -mtls); the alias is
# NOT in the certificate, to check that the host name is really verified.
for spec in tls:no mtls:yes; do IFS=: read -r n a <<<"$spec"
  docker run -d --name rm-senior-ssh-$n --network rm-senior-net --network-alias rm-senior-wrong-$n -v "$W/tls:/certs:ro" redis:7-alpine \
    redis-server --port 0 --tls-port 6379 --tls-cert-file /certs/server.crt --tls-key-file /certs/server.key \
    --tls-ca-cert-file /certs/ca.crt --tls-auth-clients $a --save "" >/dev/null
done
docker run -d --name rm-senior-sshd --network rm-senior-net -p 127.0.0.1:2201:22 -v "$W/keys:/keys:ro" rm-senior-sshd:test >/dev/null
# Sentinel: master 6411 + sentinel 6412 + sshd 2202 sharing one network namespace,
# so the announced 127.0.0.1:6411 is right from the host and from the sshd.
docker run -d --name rm-senior-sent -p 127.0.0.1:6411:6411 -p 127.0.0.1:6412:26379 -p 127.0.0.1:2202:2222 redis:7-alpine \
  redis-server --port 6411 --requirepass masterpw --masterauth masterpw --save "" >/dev/null
docker run -d --name rm-senior-sentinel --network container:rm-senior-sent redis:7-alpine sh -c \
  'printf "port 26379\nsentinel monitor mymaster 127.0.0.1 6411 1\nsentinel auth-pass mymaster masterpw\nrequirepass sentpw\n" > /tmp/s.conf && exec redis-sentinel /tmp/s.conf' >/dev/null
docker run -d --name rm-senior-sent-sshd --network container:rm-senior-sent -e SSHD_PORT=2222 -v "$W/keys:/keys:ro" rm-senior-sshd:test >/dev/null
# Clusters: plain 6420-6422, TLS 6430-6432
docker run -d --name rm-senior-cluster -p 127.0.0.1:6420-6422:6420-6422 -v "$H/cluster.sh:/c.sh:ro" redis:7-alpine sh /c.sh 6420 >/dev/null
docker run -d --name rm-senior-tls-cluster -p 127.0.0.1:6430-6432:6430-6432 -v "$H/cluster.sh:/c.sh:ro" -v "$W/tls:/certs:ro" redis:7-alpine sh /c.sh 6430 tls >/dev/null
sleep 8

cat <<ENV
export REDIS_TEST_URL=127.0.0.1:6403
export RM_IT_TLS=127.0.0.1:6401 RM_IT_TLS_MTLS=127.0.0.1:6402 RM_IT_TLS_DIR='$W/tls'
export RM_IT_SSH=127.0.0.1:2201 RM_IT_SSH_TARGET=rm-senior-ssh-redis:6379 RM_IT_SSH_USER=tester RM_IT_SSH_PASSWORD=testpw
export RM_IT_SSH_KEY='$W/keys/id_ed25519' RM_IT_SSH_RSA_KEY='$W/keys/id_rsa' RM_IT_SSH_RSA_PASS=keypass
export RM_IT_QA_TLS_VIA_SSH=rm-senior-ssh-tls:6379 RM_IT_SSH_MTLS_TARGET=rm-senior-ssh-mtls:6379
export RM_IT_SENTINEL=127.0.0.1:6412 RM_IT_SENTINEL_MASTER=mymaster RM_IT_SENTINEL_PASSWORD=sentpw RM_IT_SENTINEL_MASTER_PASSWORD=masterpw
export RM_IT_SENTINEL_SSH=127.0.0.1:2202 RM_IT_SENTINEL_VIA_SSH=127.0.0.1:26379
export RM_IT_CLUSTER=127.0.0.1:6420 RM_IT_TLS_CLUSTER=127.0.0.1:6430
ENV
