FROM debian:stable-slim
RUN apt-get update -q && apt-get install -qy --no-install-recommends openssh-server xauth x11-utils x11-apps procps mc putty-tools sudo sudo-rs && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash -G sudo test && echo 'test:test' | chpasswd && mkdir -p /run/sshd && ssh-keygen -A
# Someone whose `sudo` is the one written in Rust, and someone who may not use it.
RUN for u in rust nobody2; do useradd -m -s /bin/bash $u && echo "$u:test" | chpasswd; done && usermod -aG sudo rust \
 && mkdir /home/rust/bin && ln -s /usr/bin/sudo-rs /home/rust/bin/sudo && echo 'PATH=$HOME/bin:$PATH' > /home/rust/.bashrc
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
