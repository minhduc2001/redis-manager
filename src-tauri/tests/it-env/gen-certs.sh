#!/bin/sh
# Generates a throw-away CA, a server cert (127.0.0.1 / localhost / the TLS redis
# behind the SSH test server) and a client cert for mTLS.
set -e
apk add --no-cache openssl >/dev/null
cd /certs
openssl genrsa -out ca.key 2048 2>/dev/null
openssl req -x509 -new -key ca.key -sha256 -days 30 -subj "/CN=rm-senior-test-ca" -out ca.crt
openssl genrsa -out server.key 2048 2>/dev/null
openssl req -new -key server.key -subj "/CN=localhost" -out server.csr
printf "subjectAltName=IP:127.0.0.1,DNS:localhost,DNS:rm-senior-ssh-tls,DNS:rm-senior-ssh-mtls\nextendedKeyUsage=serverAuth,clientAuth\n" > server.ext
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 -sha256 -extfile server.ext -out server.crt 2>/dev/null
openssl genrsa -out client.key 2048 2>/dev/null
openssl req -new -key client.key -subj "/CN=rm-client" -out client.csr
printf "extendedKeyUsage=clientAuth\n" > client.ext
openssl x509 -req -in client.csr -CA ca.crt -CAkey ca.key -CAcreateserial -days 30 -sha256 -extfile client.ext -out client.crt 2>/dev/null
chmod 644 *.key *.crt
ls
