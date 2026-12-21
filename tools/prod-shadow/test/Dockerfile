# Testbank für den Prod-Schatten: Debian 12 mit systemd als PID 1 (wie die A7S), nft, Python, jq, curl.
# Nur lokal (Colima-Profil rs-build), nie auf einem Gerät. Bau: docker build -t dvhub-rs-shadowtest:1 tools/prod-shadow/test
FROM debian:bookworm-slim
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv nftables python3 jq curl iproute2 procps dbus ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && systemctl mask systemd-udevd.service systemd-udevd-kernel.socket systemd-udevd-control.socket systemd-resolved.service systemd-timesyncd.service getty.target console-getty.service
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
