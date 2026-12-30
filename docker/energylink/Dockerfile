# syntax=docker/dockerfile:1.7
#
# DVhub 1.1 EnergyLink — EIN Container mit DVhub (Rust), PostgreSQL 17/TimescaleDB und dvhub-eebus (Go).
# Vorlage: docker/energylink/Dockerfile des Node-Zweigs feat/energylink-container (104a1199). Unterschiede:
#   * DVhub ist das statische Rust-Binary `dvhub` (musl), kein Node.
#   * Kein eigener EOS-Prozess: OHMRAKEL/GENETIC rechnen in dvhub (Rust-Kern eingebaut, kein Python).
#   * 1.1 steuert wie 1.0.x; nur lesend allein mit DVHUB_READ_ONLY=1.
#
# Nur über docker/energylink/build.sh bauen (reproduzierbar je Commit): die Kontexte kommen fertig geprüft:
#   ts     PostgreSQL 17 + TimescaleDB (bikinibottomcapital/timescaledb-slim, wie 1.0.x)
#   bins   <arch>/dvhub (Rust, je Commit), <arch>/dvhub-eebus (Go, offline am Node-Stand), SHA256SUMS
#   node   Dateien des Node-Stands (public/, hersteller/, config.example.json, VPN-Helfer, Healthcheck)
#
# Alpine 3.23: TimescaleDB ist gegen dessen Bibliotheken gebaut (wie 1.0.x).
# Reihenfolge: Selten Geändertes zuerst — ein Update tauscht dann nur die letzten Schichten.
# Genau EIN Datenordner: /data (gleicher Aufbau wie der 1.0.x-Kombi-Container, Update/Rückweg = Tausch).

ARG ALPINE_IMAGE=alpine:3.23

# ---------------------------------------------------------------------------
# PostgreSQL/TimescaleDB ohne Entwicklerdateien und ohne Perl/Python/Tcl
# ---------------------------------------------------------------------------
FROM ts AS pg
RUN set -eux; \
    lib=/usr/local/lib/postgresql; ext=/usr/local/share/postgresql/extension; \
    rm -rf "$lib/pgxs" "$lib/bitcode" "$lib"/llvmjit* "$lib"/*plperl* "$lib"/*plpython* "$lib"/*pltcl* \
           "$ext"/*plperl* "$ext"/*plpython* "$ext"/*pltcl*; \
    # Nur die gebaute TimescaleDB-Version (das offizielle Image für armv7 bringt ~44 alte Versionen für Upgrades mit,
    # >1 GB). Bleiben: Lader timescaledb.so, Module der Version, Einstiegs- und Update-Skripte auf diese Version.
    v=$(sed -n "s/^default_version = '\(.*\)'/\1/p" "$ext/timescaledb.control"); test -n "$v"; \
    for f in "$lib"/timescaledb-*.so; do case "$f" in *-"$v".so) ;; *) rm -f "$f";; esac; done; \
    for f in "$ext"/timescaledb--*.sql; do case "$f" in *--"$v".sql) ;; *) rm -f "$f";; esac; done; \
    mkdir -p /out/bin /out/lib /out/share; \
    # pg_dump/pg_restore: Sicherung und Wiederherstellung aus der Oberfläche (DVHUB_PG_BIN_DIR).
    for b in postgres initdb pg_ctl pg_isready pg_controldata pg_resetwal psql pg_dump pg_restore; do \
      cp -a "/usr/local/bin/$b" /out/bin/; \
    done; \
    cp -a /usr/local/lib/libpq.so* "$lib" /out/lib/; \
    cp -a /usr/local/share/postgresql /out/share/

# ---------------------------------------------------------------------------
# Laufzeit
# ---------------------------------------------------------------------------
FROM ${ALPINE_IMAGE} AS runtime
ARG TARGETARCH
# voll = wie 1.0.x (VPN zum Direktvermarkter, Fern-Support, EEBUS-mDNS); schlank = nur DVhub + Datenbank.
ARG BETRIEB=voll
# intern = Kombi-Container (PostgreSQL/TimescaleDB im selben Container); extern = nur DVhub für das
# Mehr-Container-Compose (docker/compose.yml, Datenbank im eigenen Container wie 1.0.x), mit psql/pg_dump für Sicherungen.
ARG DB=intern

# bash/tini/su-exec/setpriv: Start-Skript und Rechte; jq: Config-Vorbereitung ohne Node; tzdata wie 1.0.x;
# icu … zstd: Bibliotheken von PostgreSQL/TimescaleDB (wie 1.0.x).
RUN set -eux; \
    apk add --no-cache bash tini su-exec setpriv tzdata jq \
      $([ "$DB" = intern ] && echo icu-libs krb5-libs libedit libldap libuuid libxml2 libxslt lz4-libs zstd-libs \
        || echo postgresql17-client); \
    case "$DB" in intern|extern) ;; *) echo "DB=$DB unbekannt (intern|extern)" >&2; exit 1 ;; esac; \
    case "$BETRIEB" in \
      voll) apk add --no-cache openvpn wireguard-tools sudo iproute2 procps nftables avahi dbus \
              openssh-client-default openssh-keygen openssh-server autossh; \
            # OpenVPN 2.6 (Alpine 3.23) richtet den Tunnel über /sbin/ip ein, das sperrt `--script-security 0` in
            # dvhub-vpn. 2.7 (wie 1.0.x) macht es selbst.
            case "$(apk info -v 2>/dev/null | grep "^openvpn-[0-9]")" in \
              openvpn-2.[0-6].*) apk add --no-cache --repository=https://dl-cdn.alpinelinux.org/alpine/v3.25/main 'openvpn>2.7' ;; \
            esac ;; \
      schlank) ;; \
      *) echo "BETRIEB=$BETRIEB unbekannt (voll|schlank)" >&2; exit 1 ;; \
    esac; \
    getent group postgres >/dev/null || addgroup -g 70 -S postgres; \
    getent passwd postgres >/dev/null || adduser -u 70 -G postgres -S -H -s /bin/sh postgres; \
    addgroup -g 10001 -S dvhub; adduser -u 10001 -G dvhub -S -H -s /bin/sh dvhub; \
    mkdir -p /usr/share/dvhub; apk info -v 2>/dev/null | sort > /usr/share/dvhub/pakete.txt

# Nur intern: PostgreSQL/TimescaleDB aus dem Bau-Abschnitt (extern: Merker für das Start-Skript).
RUN --mount=from=pg,target=/pg set -eu; \
    if [ "$DB" = intern ]; then cp -a /pg/out/. /usr/local/; else touch /usr/share/dvhub/db-extern; fi

# Passt alles zusammen? Fehlt eine Bibliothek, scheitert der Bau, nicht das Gerät.
RUN set -eu; \
    if [ "$DB" = extern ]; then PATH=/usr/libexec/postgresql17:$PATH; pg_dump --version; psql --version; exit 0; fi; \
    postgres --version; initdb --version; psql --version; pg_dump --version; \
    for f in /usr/local/bin/postgres /usr/local/bin/initdb /usr/local/bin/psql /usr/local/bin/pg_dump; do \
      if ldd "$f" 2>&1 | grep -i 'not found\|error loading'; then exit 1; fi; \
    done; \
    d="$(mktemp -d)"; chown postgres:postgres "$d"; \
    su-exec postgres initdb -D "$d/db" --locale=en_US.utf8 --encoding=UTF8 -A trust >/dev/null; \
    printf 'CREATE EXTENSION timescaledb;\nSELECT extversion FROM pg_extension WHERE extname = $$timescaledb$$;\n' \
      | su-exec postgres postgres --single -D "$d/db" -c shared_preload_libraries=timescaledb postgres > "$d/out" 2>&1 \
      || { cat "$d/out"; exit 1; }; \
    grep 'extversion = ' "$d/out" || { cat "$d/out"; exit 1; }; \
    rm -rf "$d"

# Node-Stand: Oberfläche, Herstellerprofile, Vorlage der Config (A7/A9: unverändert aus Node).
COPY --from=node dvhub/public /opt/dvhub/dvhub/public
COPY --from=node dvhub/hersteller /opt/dvhub/dvhub/hersteller
COPY --from=node dvhub/config.example.json /opt/dvhub/dvhub/config.example.json
COPY --from=node LICENSE.md LICENSE-ECL-1.0.md THIRD-PARTY-LICENSES.md THIRD-PARTY-1.1.md /opt/dvhub/
COPY --from=node --chmod=0755 docker/dvhub-healthcheck.sh /usr/local/bin/dvhub-healthcheck

# Ordner wie 1.0.x: Kombi /data/…, Mehr-Container wie das Node-Image /etc/dvhub und /var/lib/dvhub (build.sh setzt sie).
ARG APP_CONFIG=/data/config/config.json
# VPN-Helfer (root-eigen, wie 1.0.x); er sucht die Profile im Ordner der Config dieses Images. Nur „voll“.
RUN --mount=from=node,target=/n set -eu; \
    if [ "$BETRIEB" = voll ]; then \
      cdir=$(dirname "$APP_CONFIG"); \
      mkdir -p /usr/local/libexec; install -m 0755 /n/dvhub-modbus-redirect.sh /usr/local/libexec/dvhub-modbus-redirect; \
      sed -e 's|^CONFIG_DIR="@CONFIG_DIR@"$|CONFIG_DIR="'"$cdir"'"|' \
          -e 's|^SERVICE_USER="@SERVICE_USER@"$|SERVICE_USER="dvhub"|' \
          -e 's|^INSTALLED="@INSTALLED@"$|INSTALLED="1"|' /n/dvhub-vpn.sh > /usr/local/libexec/dvhub-vpn; \
      chmod 0755 /usr/local/libexec/dvhub-vpn; \
      grep -qx 'INSTALLED="1"' /usr/local/libexec/dvhub-vpn; \
      grep -qx "CONFIG_DIR=\"$cdir\"" /usr/local/libexec/dvhub-vpn; \
      printf '%s\n' \
        'Defaults:dvhub !requiretty' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn up *' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn down' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn openvpn status' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard up *' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard down *' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-vpn wireguard status' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-modbus-redirect add *' \
        'dvhub ALL=(root) NOPASSWD: /usr/local/libexec/dvhub-modbus-redirect del' \
        > /etc/sudoers.d/dvhub-vpn; \
      chmod 0440 /etc/sudoers.d/dvhub-vpn; visudo -cq; \
    fi

# EEBUS-Knoten (Go, statisch) — ändert sich nur mit dem Node-Stand. sha256 aus build.sh hart geprüft.
RUN --mount=from=bins,target=/b set -eu; \
    cd /b && grep " $TARGETARCH/dvhub-eebus\$" SHA256SUMS | sha256sum -c -; \
    install -m 0755 "/b/$TARGETARCH/dvhub-eebus" /usr/local/bin/dvhub-eebus; \
    install -m 0644 /b/dvhub-eebus.version /usr/share/dvhub/dvhub-eebus.version

COPY --chmod=0755 dvhub-energylink.sh /usr/local/bin/dvhub-energylink

# Ab hier ändert sich jeder Commit: das Rust-Binary.
RUN --mount=from=bins,target=/b set -eu; \
    cd /b && grep " $TARGETARCH/dvhub\$" SHA256SUMS | sha256sum -c -; \
    install -m 0755 "/b/$TARGETARCH/dvhub" /usr/local/bin/dvhub; \
    dvhub version

ARG VCS_REF=unknown
ARG APP_VERSION=unknown
ARG NODE_REF=unknown
ARG APP_DATA_DIR=/data/app
ARG PG_BIN_DIR=/usr/local/bin
ARG UPDATE_VIA=""
LABEL org.opencontainers.image.title="DVhub EnergyLink 1.1" \
      org.opencontainers.image.description="DVhub 1.1 (Rust), PostgreSQL/TimescaleDB und EEBUS in einem Container (SPiNE EnergyLink One)" \
      org.opencontainers.image.licenses="SEE LICENSE IN LICENSE.md" \
      org.opencontainers.image.version="${APP_VERSION}" \
      org.opencontainers.image.revision="${VCS_REF}" \
      net.dvhub.node-ref="${NODE_REF}" \
      net.dvhub.betrieb="${BETRIEB}" \
      net.dvhub.db="${DB}"

# DVHUB_SPINE_API=auto: lokale API des EnergyLink (http://local-api, sonst 127.0.0.1) für die Geräteliste, nur lesend.
# Ordner in /data wie 1.0.x. DVHUB_PG_BIN_DIR: pg_dump/pg_restore liegen hier in /usr/local/bin.
ENV TZ=Europe/Berlin \
    DVHUB_VERSION=${APP_VERSION} \
    DVHUB_REVISION=${VCS_REF} \
    DVHUB_NODE_REF=${NODE_REF} \
    DVHUB_HTTP_PORT=8080 \
    DVHUB_SPINE_API=auto \
    DV_SERVICE_USE_SUDO=0 \
    DVHUB_RUNTIME=container \
    DVHUB_UPDATE_VIA=${UPDATE_VIA} \
    DVHUB_PG_BIN_DIR=${PG_BIN_DIR} \
    DV_APP_CONFIG=${APP_CONFIG} \
    DV_DATA_DIR=${APP_DATA_DIR} \
    DVHUB_PUBLIC_DIR=/opt/dvhub/dvhub/public \
    DVHUB_PROFILES_DIR=/opt/dvhub/dvhub/hersteller

WORKDIR /opt/dvhub/dvhub
# Absichtlich ohne VOLUME (wie 1.0.x): ein vergessenes /data soll warnen, nicht still ein Volume anlegen.
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=10s --start-period=180s --retries=3 \
  CMD ["/usr/local/bin/dvhub-healthcheck"]

STOPSIGNAL SIGTERM
ENTRYPOINT ["/sbin/tini", "--", "/usr/local/bin/dvhub-energylink"]
