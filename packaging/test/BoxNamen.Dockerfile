# Wegwerf-Box für deb-namen.sh: Debian mit systemd, systemd-resolved und NetworkManager.
ARG BASE=debian:bookworm
FROM ${BASE}
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends systemd systemd-sysv systemd-resolved network-manager dbus iproute2 procps kmod e2fsprogs \
 && systemctl disable systemd-resolved NetworkManager NetworkManager-wait-online systemd-networkd 2>/dev/null; rm -rf /var/lib/apt/lists/*; true
# systemd-binfmt würde die binfmt-Tabelle der ganzen Colima-VM leeren.
RUN systemctl mask systemd-binfmt.service proc-sys-fs-binfmt_misc.automount proc-sys-fs-binfmt_misc.mount systemd-logind.service getty.target console-getty.service systemd-udevd.service systemd-timesyncd.service
CMD ["/lib/systemd/systemd"]
