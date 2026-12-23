#!/bin/sh
# $1 = base port, $2 = "tls" for a TLS cluster
B=$1
for i in 0 1 2; do
  P=$((B+i)); mkdir -p /data/$P
  if [ "$2" = tls ]; then
    redis-server --port 0 --tls-port $P --tls-cluster yes --tls-replication yes --tls-cert-file /certs/server.crt --tls-key-file /certs/server.key --tls-ca-cert-file /certs/ca.crt --tls-auth-clients no \
      --cluster-enabled yes --cluster-config-file /data/$P/nodes.conf --dir /data/$P --save "" --daemonize yes
  else
    redis-server --port $P --cluster-enabled yes --cluster-config-file /data/$P/nodes.conf --dir /data/$P --save "" --daemonize yes
  fi
done
sleep 1
if [ "$2" = tls ]; then T="--tls --cacert /certs/ca.crt"; else T=""; fi
yes yes | redis-cli $T --cluster create 127.0.0.1:$B 127.0.0.1:$((B+1)) 127.0.0.1:$((B+2)) --cluster-yes >/tmp/create.log 2>&1
echo created; tail -f /dev/null
