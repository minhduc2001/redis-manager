FROM alpine:3.20
RUN apk add --no-cache openssh-server openssh-keygen \
 && ssh-keygen -A \
 && adduser -D -s /bin/sh tester \
 && echo "tester:testpw" | chpasswd \
 && sed -i 's/^#\?AllowTcpForwarding.*/AllowTcpForwarding yes/; s/^#\?PasswordAuthentication.*/PasswordAuthentication yes/; s/^#\?GatewayPorts.*/GatewayPorts no/' /etc/ssh/sshd_config \
 && echo "PubkeyAuthentication yes" >> /etc/ssh/sshd_config
COPY entry.sh /entry.sh
EXPOSE 22
CMD ["sh", "/entry.sh"]
