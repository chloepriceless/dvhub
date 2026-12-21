#!/bin/sh
# summe.sh <csv> [von_epoch] [bis_epoch] — Spitzen und Mittel eines Messlaufs (MiB), Schreibmenge in MiB/h
awk -F, -v von="${2:-0}" -v bis="${3:-99999999999}" 'NR>1 && $1>=von && $1<=bis {
  n++; if(n==1){w0=$16; c0=$15; t0=$1}
  for(i=2;i<=14;i++){ if($i>m[i]) m[i]=$i; s[i]+=$i }
  w1=$16; c1=$15; t1=$1; o=$7; hi=$8; mx=$9; if($18>mp) mp=$18; if($14>ps) ps=$14 }
 END{ if(n==0){print "keine Daten"; exit}
  dt=t1-t0; if(dt<1) dt=1
  printf "pssSpitze=%.0f pssMittel=%.0f dvhub=%.0f pgMain=%.0f pgRest=%.0f other=%.0f | cgSpitze=%d anonSpitze=%d fileSpitze=%d shmemSpitze=%d kernelSpitze=%d | oom_kill=%d high=%d max=%d | cpuMittel=%.1f%% | schreiben=%.1f MiB/h (%.1f MiB in %ds) proz=%d n=%d\n",
   m[14], s[14]/n, m[10], m[11], m[12], m[13], m[2], m[3], m[4], m[5], m[6], o, hi, mx, (c1-c0)/1e6/dt*100, (w1-w0)*512/1048576/dt*3600, (w1-w0)*512/1048576, dt, mp, n }' "$1"
