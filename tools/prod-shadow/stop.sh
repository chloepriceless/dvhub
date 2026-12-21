#!/bin/sh
# Prod-Schatten sauber beenden (Rust zuerst, dann Proxy, Netzfilter, Rust-Mitschrieb; mit --alles auch der Node-Mitschrieb).
# Daten bleiben in out/. Hinterlässt nichts: keine Units, keine nft-Tabellen, kein tmpfs (das Arbeitsverzeichnis des Dienstes
# lag im Mount-Namensraum der Unit und verschwindet mit ihr).
D=${SHADOW_DIR:-/root/dvhub-rs-shadow}
rm -f "$D/go"
systemctl stop dvhub-rs-shadow 2>/dev/null
systemctl stop dvhub-rs-shadow-rustlog 2>/dev/null
systemctl stop dvhub-rs-shadow-proxy 2>/dev/null
nft delete table inet dvhub_rs_shadow 2>/dev/null
nft delete table inet dvhub_rs_shadow_svc 2>/dev/null
[ "${1:-}" = "--alles" ] && { systemctl stop dvhub-rs-shadow-nodelog 2>/dev/null; systemctl stop dvhub-rs-shadow-watchdog 2>/dev/null; }
systemctl reset-failed dvhub-rs-shadow dvhub-rs-shadow-proxy dvhub-rs-shadow-nodelog dvhub-rs-shadow-rustlog dvhub-rs-shadow-watchdog 2>/dev/null
systemctl list-units --all 'dvhub-rs-shadow*' --no-legend
nft list tables | grep dvhub_rs_shadow || echo "nft-Tabellen entfernt"
true
