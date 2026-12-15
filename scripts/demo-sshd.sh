#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu
test -n "$DEMO_AUTHORIZED_KEY"
if test -d /var/run/jewel-engine; then
  groupadd -f -g 2375 demo-engine
  usermod -aG demo-engine jewel
  ln -sf /var/run/jewel-engine/docker.sock /var/run/docker.sock
fi
install -d -m 700 -o jewel -g jewel /home/jewel/.ssh
printf '%s\n' "$DEMO_AUTHORIZED_KEY" > /home/jewel/.ssh/authorized_keys
chown jewel:jewel /home/jewel/.ssh/authorized_keys /home/jewel/.jewel
chmod 600 /home/jewel/.ssh/authorized_keys
ssh-keygen -A
exec /usr/sbin/sshd -D -e -h /etc/ssh/ssh_host_ed25519_key -o PermitRootLogin=no \
  -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no -o AllowUsers=jewel \
  -o AuthenticationMethods=publickey -o PidFile=/run/sshd.pid
