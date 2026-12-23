#!/usr/bin/env bash
# Remove everything setup.sh created (only rm-senior-* resources).
docker rm -f rm-senior-tls rm-senior-mtls rm-senior-plain rm-senior-ssh-redis rm-senior-ssh-tls rm-senior-ssh-mtls rm-senior-sshd \
  rm-senior-sentinel rm-senior-sent-sshd rm-senior-sent rm-senior-cluster rm-senior-tls-cluster >/dev/null 2>&1 || true
docker network rm rm-senior-net >/dev/null 2>&1 || true
docker rmi rm-senior-sshd:test >/dev/null 2>&1 || true
rm -rf "${RM_IT_DIR:-${TMPDIR:-/tmp}/rm-it-env}"
