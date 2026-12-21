# Prüfstand „frische native Box“ für packaging/install.sh (P19): Debian bookworm, systemd als PID 1, PostgreSQL 15
# aus Debian (ohne TimescaleDB – die gibt es nur aus der Timescale-Paketquelle), KEIN Node, kein DVhub-Code.
# systemd-binfmt ist maskiert: es leert sonst die binfmt-Tabelle der ganzen Colima-VM (Node-boxsim, 27.10.2026).
FROM debian:bookworm-slim
ENV container=docker DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends systemd systemd-sysv dbus procps openssh-client \
      postgresql ca-certificates sudo openssh-server && rm -rf /var/lib/apt/lists/* \
 && ! command -v node && ! command -v python3 && ! command -v jq \
 && systemctl mask systemd-binfmt.service proc-sys-fs-binfmt_misc.automount proc-sys-fs-binfmt_misc.mount \
      systemd-logind.service getty.target console-getty.service systemd-udevd.service systemd-timesyncd.service 2>/dev/null; true
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
