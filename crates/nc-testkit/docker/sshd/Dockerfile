# TEST-ONLY IMAGE. Every key in this directory (host_key_a/b, client_key) is
# committed on purpose, is public knowledge, and protects nothing. Never reuse
# any of them, and never run this image anywhere but a local test machine/CI.
FROM alpine:3.19

RUN apk add --no-cache openssh-server \
 && adduser -D -s /bin/sh tester \
 && echo 'tester:tester-pass' | chpasswd \
 && mkdir -p /home/tester/.ssh /run/sshd

# Fixed host key (ed25519). host_key_b can be copied over it at container start.
COPY host_key_a /etc/ssh/ssh_host_ed25519_key
COPY host_key_a.pub /etc/ssh/ssh_host_ed25519_key.pub
COPY client_key.pub /home/tester/.ssh/authorized_keys
COPY sshd_config /etc/ssh/sshd_config
COPY entrypoint.sh /entrypoint.sh

RUN chmod 600 /etc/ssh/ssh_host_ed25519_key \
 && chmod 700 /home/tester/.ssh \
 && chmod 600 /home/tester/.ssh/authorized_keys \
 && chown -R tester:tester /home/tester/.ssh

EXPOSE 22
ENTRYPOINT ["/entrypoint.sh"]
