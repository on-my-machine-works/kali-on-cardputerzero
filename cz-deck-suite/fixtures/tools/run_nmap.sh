#!/bin/bash
# Real nmap runs against 127.0.0.0/8 only, with temporary local listeners.
set -u
OUT="$(cd "$(dirname "$0")/../netmap" && pwd)"
W=$(mktemp -d)
cd $W
python3 -m http.server 8080 --bind 127.0.0.1 >/dev/null 2>&1 &
P1=$!
python3 -m http.server 8000 --bind 127.0.0.1 >/dev/null 2>&1 &
P2=$!
nc -lk 127.0.0.1 2222 >/dev/null 2>&1 &
P3=$!
openssl req -x509 -newkey rsa:2048 -nodes -keyout k.pem -out c.pem -days 30 -subj "/CN=cz-local" >/dev/null 2>&1
sudo openssl s_server -quiet -accept 127.0.0.1:443 -cert c.pem -key k.pem -www >/dev/null 2>&1 &
P4=$!
sleep 2
nmap -sn -oX - --stats-every 1s 127.0.0.1-6 > $OUT/nmap_sn.xml; echo "sn rc=$?"
nmap -F -oX - --stats-every 1s 127.0.0.1 > $OUT/nmap_F.xml; echo "F rc=$?"
nmap -sV --version-light -p 22,53,80,443,8080 -oX - --stats-every 1s 127.0.0.1 > $OUT/nmap_sV.xml; echo "sV rc=$?"
kill $P1 $P2 $P3 2>/dev/null
sudo pkill -f "openssl s_server -quiet -accept 127.0.0.1:443"
rm -rf $W
