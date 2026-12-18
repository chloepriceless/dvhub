#!/bin/sh
# optimizer-an.sh — Preisreihe in die DB, Optimierer (primarySource eos) in der Config einschalten
cd /root
chroot /img su-exec postgres psql -XAtq -h /var/run/postgresql -p 5433 -U postgres -d dvhub -v ON_ERROR_STOP=1 < /root/preise.sql
chroot /img jq '.optimizer = ((.optimizer // {}) + {"enabled": true, "primarySource": "eos", "eosProxy": {"enabled": true}})' /data/config/config.json > /sd/data/config/c.new && cat /sd/data/config/c.new > /sd/data/config/config.json; rm -f /sd/data/config/c.new
