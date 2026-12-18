#!/bin/sh
# lauf.sh <etikett> <fall>... — Stack läuft schon (stack-up.sh). Misst alle Fälle nacheinander (nie gleichzeitig) und
# schreibt je Fall eine Auswertungszeile nach /root/ergebnis-<etikett>.txt
TAG=$1; shift
CSV=/root/m-$TAG.csv; RES=/root/ergebnis-$TAG.txt; : > $RES; : > /root/faelle.log
touch /tmp/messen.stop; sleep 12; pkill -f messen.sh 2>/dev/null
(setsid sh /root/messen.sh $CSV 5 >/dev/null 2>&1 &)
sleep 10
for f in "$@"; do
  sh /root/faelle.sh $f >/root/fall-$f.out 2>&1
  sleep 20
done
touch /tmp/messen.stop; sleep 12
while IFS=';' read -r k name von bis rc info; do
  [ "$k" = FALL ] || continue
  echo "$name | $(/root/summe.sh $CSV $von $bis) | rc=$rc $info" >> $RES
done < /root/faelle.log
echo "GESAMT | $(/root/summe.sh $CSV) | events: $(tr '\n' ' ' < /sys/fs/cgroup/stack/memory.events)" >> $RES
echo FERTIG >> $RES
