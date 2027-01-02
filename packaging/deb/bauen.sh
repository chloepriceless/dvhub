#!/bin/bash
# Läuft im Bau-Container (build-deb.sh): Dateibaum des Images in ein .deb packen, je Commit bitgleich.
set -euo pipefail
export SOURCE_DATE_EPOCH=$CT
B=/b R=/b/usr/lib/dvhub
mkdir -p "$R" "$B/usr/lib/systemd/system" "$B/DEBIAN"
tar xf /wurzel/root.tar -C "$R" --numeric-owner --exclude='dev/*' --exclude='proc/*' --exclude='sys/*' --exclude='run/*' --exclude=.dockerenv
mkdir -p "$R"/{dev,proc,sys,run,data,tmp}; chmod 1777 "$R/tmp"
# Einhängepunkte für Namensauflösung des Geräts (dvhub.service BindReadOnlyPaths).
: > "$R/etc/resolv.conf"; : > "$R/etc/hosts"
sed -e "s/@APP_VERSION@/$APPV/; s/@REV@/$REV/" /in/dvhub.service.in > "$B/usr/lib/systemd/system/dvhub.service"
chmod 0644 "$B/usr/lib/systemd/system/dvhub.service"
install -m 0644 /in/dvhub-datenplatte-sync.service /in/dvhub-netzdateien.service "$B/usr/lib/systemd/system/"
install -D -m 0755 /in/dvhub-netzdateien "$B/usr/libexec/dvhub-netzdateien"
install -D -m 0755 /in/dvhub-datenplatte "$B/usr/sbin/dvhub-datenplatte"
install -D -m 0755 /in/dvhub-befehl "$B/usr/sbin/dvhub"
SIZE_KB=$(du -sk "$B/usr" | cut -f1)
for f in preinst postinst prerm postrm; do sed "s/@SIZE_KB@/$SIZE_KB/" "/in/debian/$f" > "$B/DEBIAN/$f"; chmod 0755 "$B/DEBIAN/$f"; done
sed -e "s/@VERSION@/$V/; s/@ARCH@/$A/; s/@SIZE@/$SIZE_KB/" /in/debian/control.in > "$B/DEBIAN/control"
chown -R 0:0 "$B/DEBIAN" "$B/usr/lib/systemd" "$B/usr/sbin" "$B/usr/libexec"; find "$B" -newermt "@$CT" -exec touch -h -d "@$CT" {} +
dpkg-deb -Zzstd -z12 --build "$B" "/dvhub_${V}_$A.deb" >/dev/null
dpkg-deb -f "/dvhub_${V}_$A.deb" Package Version Architecture Installed-Size
