FROM debian:stable-slim
RUN apt-get update -q && apt-get install -qy --no-install-recommends openssh-server xauth x11-utils x11-apps procps mc putty-tools && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash test && echo 'test:test' | chpasswd && mkdir -p /run/sshd && ssh-keygen -A
RUN printf 'X11Forwarding yes\nX11UseLocalhost yes\nAllowTcpForwarding yes\nMaxStartups 100\nTrustedUserCAKeys /keys/ca.pub\n' > /etc/ssh/sshd_config.d/test.conf
# Throwaway keys for the login tests, which fetch them from /keys.
RUN mkdir /keys /home/test/.ssh && cd /keys \
 && ssh-keygen -q -t ed25519 -N '' -f plain && ssh-keygen -q -t rsa -b 3072 -N '' -f rsa \
 && ssh-keygen -q -t ed25519 -N secret -f locked \
 && puttygen plain -O private -o plain.ppk \
 && cat plain.pub rsa.pub locked.pub > /home/test/.ssh/authorized_keys \
 && ssh-keygen -q -t ed25519 -N '' -f ca && ssh-keygen -q -t ed25519 -N '' -f signed && ssh-keygen -q -s ca -I test -n test signed.pub \
 && chown -R test:test /keys /home/test/.ssh && chmod 700 /home/test/.ssh
CMD ["/usr/sbin/sshd", "-D", "-e"]
