FROM debian:stable-slim
RUN apt-get update -q && apt-get install -qy --no-install-recommends openssh-server xauth x11-utils procps && rm -rf /var/lib/apt/lists/*
RUN useradd -m -s /bin/bash test && echo 'test:test' | chpasswd && mkdir -p /run/sshd && ssh-keygen -A
RUN printf 'X11Forwarding yes\nX11UseLocalhost yes\nAllowTcpForwarding yes\n' > /etc/ssh/sshd_config.d/test.conf
CMD ["/usr/sbin/sshd", "-D", "-e"]
