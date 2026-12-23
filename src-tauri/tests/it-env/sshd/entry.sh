mkdir -p /home/tester/.ssh
cat /keys/*.pub > /home/tester/.ssh/authorized_keys 2>/dev/null
chown -R tester:tester /home/tester/.ssh && chmod 700 /home/tester/.ssh && chmod 600 /home/tester/.ssh/authorized_keys
PORT=${SSHD_PORT:-22}
exec /usr/sbin/sshd -D -e -p $PORT
