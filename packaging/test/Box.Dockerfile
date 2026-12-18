# Prüfstand „native Box“ für den Rückweg 1.0.x ↔ 1.1 mit dvhub-release (wie scripts/release/boxsim des Node-Stands):
# Debian bookworm, systemd als PID 1, Node 22 (für 1.0.x und den Helfer). Kein DVhub-Code im Image.
# systemd-binfmt ist maskiert: es leert sonst die binfmt-Tabelle der ganzen Colima-VM (Node-boxsim, 27.10.2026).
FROM node:22-bookworm-slim
ENV container=docker DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus procps openssh-client \
      python3 sudo iproute2 ca-certificates && rm -rf /var/lib/apt/lists/* \
 && ln -sf "$(command -v node)" /usr/bin/node \
 && systemctl mask systemd-binfmt.service proc-sys-fs-binfmt_misc.automount proc-sys-fs-binfmt_misc.mount \
      systemd-logind.service getty.target console-getty.service systemd-udevd.service systemd-timesyncd.service 2>/dev/null; true
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
