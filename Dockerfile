# syntax=docker/dockerfile:1.7
#
# DVhub — Minimal-Laufzeitimage (WS6)
#
# Gemeinsame Basis für die SPiNE-EnergyLink-App (ARM64) und einen künftigen
# Home-Assistant-Add-on-Wrapper. Bewusst SCHLANK: nur die Node-Anwendung.
#
# NICHT enthalten (Absicht, siehe .planning/T-CONTAINER-STACK-KONZEPT-2026-07-01.md):
#   * Postgres/TimescaleDB — eigener Container (docker/compose.yml) bzw.
#     externer Host (§2); nur der pg-Client ist für Backup/Restore enthalten
#   * Python-Forecast-venv — würde das Image vervielfachen;
#     der EnergyLink hat ~1 GB RAM / ~2,3 GB Disk. Die Python-Prognose bleibt dem
#     Voll-Stack-Image vorbehalten.
#   * EOS (Pro) — eigenes Image `dvhub-eos` aus dem unveränderten Akkudoktor-EOS (§6)
#   * VPN: OpenVPN und WireGuard laufen im DVhub-Container (NET_ADMIN +
#     /dev/net/tun); IPsec weiterhin nur nativ
#
# Updates laufen image-basiert. Im Container wird NICHT per git aktualisiert;
# deshalb liegt hier auch kein .git und kein git-Binary im Image.
#
# Bauen (Multi-Arch, benötigt buildx):
#   docker buildx build --platform linux/amd64,linux/arm64 \
#     --build-arg VCS_REF="$(git rev-parse --short HEAD)" \
#     -t bikinibottomcapital/dvhub:dev --push .

ARG NODE_VERSION=22-alpine
# EEBUS-Knoten: go = enbility eebus-go (Standard), c = alte C-Bridge auf openeebus
# (Rückweg: --build-arg EEBUS_IMPL=c).
ARG EEBUS_IMPL=go
ARG GO_VERSION=1.27.5

# ---------------------------------------------------------------------------
# Stage 1 — Produktionsabhängigkeiten
#
# Läuft absichtlich auf der BUILD-Plattform statt unter QEMU-Emulation: die
# Produktionsabhängigkeiten sind reines JavaScript/WASM. Verifiziert gegen
# package-lock.json (1.0.5): 168 Pakete, kein binding.gyp, kein natives
# .node-Binary — brotli-wasm ist WASM und damit architekturneutral.
#
# ACHTUNG: Kommt jemals eine Abhängigkeit mit nativem Build dazu (node-gyp,
# prebuilds), ist dieser Trick FALSCH — dann `--platform=$BUILDPLATFORM`
# entfernen, damit je Zielarchitektur echt installiert wird.
# ---------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM node:${NODE_VERSION} AS deps

WORKDIR /build
COPY dvhub/package.json dvhub/package-lock.json ./

# --omit=dev: kein eslint/playwright im Laufzeitimage.
# --ignore-scripts: keine Paket-Lifecycle-Skripte beim Installieren; keine der
# Produktionsabhängigkeiten braucht welche (siehe oben).
RUN npm ci --omit=dev --ignore-scripts --no-audit --no-fund \
    && npm cache clean --force

# ---------------------------------------------------------------------------
# Stage 2 — Laufzeit
# ---------------------------------------------------------------------------
# --- EEBUS-Knoten (dvhub-eebus) -------------------------------------------------
# Standard: Go auf enbility eebus-go (dvhub/eebus/go, PROTOKOLL.md) — statisch,
# ohne CGO, braucht keine Laufzeitbibliotheken (mDNS über Avahi per D-Bus oder
# Go-Zeroconf). Läuft auf der BUILD-Plattform und kompiliert für TARGETARCH quer,
# also ohne QEMU. Ins Image kommt nur das Binary (~14 MB arm64, ~15 MB amd64).
FROM --platform=$BUILDPLATFORM golang:${GO_VERSION}-alpine AS eebus-go
ARG TARGETARCH
COPY dvhub/eebus/go /src/eebus/go
COPY dvhub/eebus/build-go.sh /src/eebus/build-go.sh
RUN sh /src/eebus/build-go.sh --install /out "${TARGETARCH}"

# Rückweg: C-Bridge auf openeebus (NIBE), gleiches build.sh wie nativ. Wird nur
# gebaut, wenn EEBUS_IMPL=c gesetzt ist (BuildKit überspringt ungenutzte Stufen).
FROM node:${NODE_VERSION} AS eebus-c
RUN apk add --no-cache bash build-base cmake ninja pkgconf curl patch \
      openssl-dev libwebsockets-dev cjson-dev avahi-dev
COPY dvhub/eebus /src/eebus
RUN bash /src/eebus/build.sh /out

FROM eebus-${EEBUS_IMPL} AS eebus

FROM node:${NODE_VERSION} AS runtime
ARG EEBUS_IMPL

ARG VCS_REF=unknown
ARG APP_VERSION=1.0.6

LABEL org.opencontainers.image.title="DVhub" \
      org.opencontainers.image.description="Direktvermarktungs-Schnittstelle für Victron ESS — Minimal-Laufzeitimage" \
      org.opencontainers.image.source="https://github.com/chloepriceless/dvhub" \
      org.opencontainers.image.licenses="SEE LICENSE IN LICENSE.md" \
      org.opencontainers.image.version="${APP_VERSION}" \
      org.opencontainers.image.revision="${VCS_REF}"

# tzdata ist auf Alpine NICHT vorinstalliert. Ohne das Paket fällt jede
# Zeitzonenrechnung auf UTC zurück — für Preisfenster, Zeitpläne und die
# 15-Minuten-Slots wäre das ein stiller Datenfehler, kein Schönheitsfehler.
# su-exec (~10 kB) lässt den Entrypoint nach dem Setup die Rechte ablegen.
# setpriv (util-linux, ~50 kB) tut dasselbe, behält aber CAP_NET_BIND_SERVICE
# als Ambient-Recht — wie nativ systemd AmbientCapabilities. Damit lässt sich in
# der Oberfläche ein Port unter 1024 einstellen (Modbus 502 für den
# Direktvermarkter), ohne Weiterleitung auf dem Host (docker-entrypoint.sh).
# nftables (~1 MB): Ersatzweg, wenn 502 trotzdem nicht zu öffnen ist — DVhub
# lauscht auf 1502 und leitet nur am eigenen Tunnel-Interface 502 → 1502 um
# (dvhub-modbus-redirect.sh über sudo; braucht NET_ADMIN wie das VPN).
# postgresql17-client: pg_dump/pg_restore/psql für DB-Backup und -Restore aus
# der Oberfläche (services/db-backup.js, Container-Modus). Version passend zum
# DB-Container (docker/compose.yml: TimescaleDB auf PostgreSQL 17) — pg_dump
# muss mindestens so neu sein wie der Server. Die Binaries liegen unter
# /usr/libexec/postgresql17, nicht im PATH (→ DVHUB_PG_BIN_DIR).
# openvpn + wireguard-tools + sudo + iproute2 (2026-10-02): das VPN zum Direktvermarkter läuft
# IM DVhub-Container — gleicher Code wie nativ. sudo darf NUR das root-eigene
# Hilfsskript dvhub-vpn (Gegenprüfung 25.10.2026, P2; früher
# `openvpn --config …/profiles/*` und `wg-quick up|down …/profiles/*`: der
# Rest der Befehlszeile war frei, z. B. --script-security 2 --up …). Es nimmt
# einen Profilnamen, liest das Profil als dvhub, prüft es und startet nur die
# geprüfte Kopie (dvhub-vpn.sh). bash braucht es (und wg-quick). Der
# Container braucht dafür NET_ADMIN + /dev/net/tun (docker/compose.yml); mit
# Host-Netz entsteht tun0 wie nativ direkt auf dem Gerät.
# EEBUS: dvhub-eebus (Go) braucht keine Bibliotheken; dbus + avahi nur, falls
# der Host kein Avahi über D-Bus bereitstellt (docker-entrypoint.sh). Nur die
# C-Bridge (EEBUS_IMPL=c) braucht zusätzlich libwebsockets und cJSON.
# Fern-Support (2026-10-14): ssh + autossh für den Tunnel zum Relay, sshd für
# den Support-Login im Container (läuft nur, solange ein Tunnel offen ist, als
# dvhub, nur auf 127.0.0.1, nur mit dem Support-Schlüssel — docker-entrypoint.sh).
# Der dvhub-Benutzer braucht dafür eine Shell; ein Passwort hat er nicht.
RUN apk add --no-cache bash tzdata su-exec setpriv postgresql17-client openvpn wireguard-tools sudo iproute2 procps nftables \
      avahi dbus \
      openssh-client-default openssh-keygen openssh-server autossh \
    && if [ "${EEBUS_IMPL}" = "c" ]; then apk add --no-cache libwebsockets cjson avahi-libs; fi \
    && addgroup -g 10001 -S dvhub \
    && adduser -u 10001 -G dvhub -S -H -s /bin/sh dvhub \
    && printf '%s\n' \
      'Defaults:dvhub !requiretty' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn up *' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn down' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn status' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard up *' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard down *' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard status' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-modbus-redirect add *' \
      'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-modbus-redirect del' \
      > /etc/sudoers.d/dvhub-vpn \
    && chmod 0440 /etc/sudoers.d/dvhub-vpn

# DV_SERVICE_USE_SUDO=0: im Container gibt es weder systemd noch sudo.
# DV_ENABLE_SERVICE_ACTIONS bleibt bewusst UNGESETZT (Default aus) — sonst
# verlangt server.js einen apiToken und der Neustart-Pfad liefe ins Leere.
#
# DVHUB_RUNTIME=container: Update/Reboot/Restart/Timescale-Upgrade antworten
# mit einem Klartext-Hinweis statt git/apt/systemd aufzurufen (routes-api.js
# CONTAINER_REFUSED_ENDPOINTS); DB-Backup/-Restore laufen direkt als DB-Admin
# statt über sudo (services/db-backup.js pgRuntime).
ENV NODE_ENV=production \
    TZ=Europe/Berlin \
    DV_APP_CONFIG=/etc/dvhub/config.json \
    DV_DATA_DIR=/var/lib/dvhub \
    DVHUB_VERSION=${APP_VERSION} \
    DVHUB_REVISION=${VCS_REF} \
    DVHUB_HTTP_PORT=8080 \
    DV_SERVICE_USE_SUDO=0 \
    DVHUB_RUNTIME=container \
    DVHUB_PG_BIN_DIR=/usr/libexec/postgresql17

# Verzeichnislayout wie bei der nativen Installation, damit Pfade und Skripte
# (z. B. scripts/reconcile-vendor-profiles.mjs "$CONFIG_DIR" "$APP_DIR")
# unverändert funktionieren.
WORKDIR /opt/dvhub/dvhub

# Programmcode gehört root und ist für dvhub nur lesbar (Review 25.10.2026,
# P1): der Entrypoint führt beim Start als root u. a.
# scripts/reconcile-vendor-profiles.mjs aus. Gehörte der Code dvhub, könnte die
# Anwendung ihn ändern, und der nächste Container-Start liefe ihn als root.
# Die Anwendung schreibt nur nach /etc/dvhub und /var/lib/dvhub (Volumes).
# Kein nachgelagertes chown -R (das duplizierte jede Datei in eine Layer).
COPY --from=deps /build/node_modules /opt/dvhub/dvhub/node_modules
COPY dvhub/ /opt/dvhub/dvhub/
COPY scripts/reconcile-vendor-profiles.mjs /opt/dvhub/scripts/
# package.json verweist mit "SEE LICENSE IN ../LICENSE.md" hierauf.
COPY LICENSE.md LICENSE-ECL-1.0.md THIRD-PARTY-LICENSES.md /opt/dvhub/
COPY --chmod=0755 docker/docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
# Ersatzweg Modbus-Port: root-eigen (nicht dvhub), die sudoers-Regel zeigt nur hierauf.
COPY --chmod=0755 dvhub-modbus-redirect.sh /usr/local/libexec/dvhub-modbus-redirect
# VPN-Einstieg: root-eigen, Werte fest eingetragen wie nativ (HELPERS-Block in
# install.sh/post-update.sh). Ohne INSTALLED="1" liefe er im Testbetrieb —
# darum bricht der Bau ab, wenn die Ersetzung nicht greift.
COPY --chmod=0755 dvhub-vpn.sh /usr/local/libexec/dvhub-vpn
RUN sed -i -e 's|^CONFIG_DIR="@CONFIG_DIR@"$|CONFIG_DIR="/etc/dvhub"|' \
      -e 's|^SERVICE_USER="@SERVICE_USER@"$|SERVICE_USER="dvhub"|' \
      -e 's|^INSTALLED="@INSTALLED@"$|INSTALLED="1"|' \
      /usr/local/libexec/dvhub-vpn \
    && grep -qx 'INSTALLED="1"' /usr/local/libexec/dvhub-vpn \
    && grep -qx 'CONFIG_DIR="/etc/dvhub"' /usr/local/libexec/dvhub-vpn
COPY --from=eebus /out/dvhub-eebus /usr/local/bin/dvhub-eebus

RUN mkdir -p /etc/dvhub /var/lib/dvhub \
    && chown dvhub:dvhub /etc/dvhub /var/lib/dvhub

# Zustand lebt ausschließlich hier — beide müssen als Volume eingehängt werden,
# sonst verliert ein Image-Tausch Config, Lizenzbindung und appliance-id.
VOLUME ["/etc/dvhub", "/var/lib/dvhub"]

EXPOSE 8080

# busybox-wget auf /healthz (docker/dvhub-healthcheck.sh) statt einer Node-
# Laufzeit pro Prüfung: auf schwacher Hardware (eHive, Cortex-A55) kostete der
# alte Check alle 30 s eine volle Node-Instanz plus /api/status.
#
# Der Port kommt aus der CONFIG, nicht aus der Umgebung: eine mitgebrachte
# Config bringt ihren eigenen httpPort mit (ausgelieferter Default 80).
#
# Zeiten auf schwache Zielhardware ausgelegt: während der Startphase kann die
# Anwendung auf dem Pi/eHive einige Sekunden brauchen — start-period 90 s.
COPY --chmod=0755 docker/dvhub-healthcheck.sh /usr/local/bin/dvhub-healthcheck
HEALTHCHECK --interval=30s --timeout=10s --start-period=90s --retries=3 \
  CMD ["/usr/local/bin/dvhub-healthcheck"]

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["node", "server.js"]
