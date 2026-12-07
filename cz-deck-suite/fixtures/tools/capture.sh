#!/bin/bash
# Real traffic capture for fixtures/pktlens/capture.pcapng
set -u
OUT=/tmp/cz_raw_capture.pcapng
rm -f $OUT
sudo dumpcap -q -i any -f "not tcp port 22" -w $OUT -a duration:30 &
DPID=$!
sleep 3
dig +short kali.org A >/dev/null
dig +short @1.1.1.1 www.kali.org AAAA >/dev/null
dig +short @1.1.1.1 github.com A >/dev/null
dig +short @9.9.9.9 example.com MX >/dev/null
curl -s --max-time 15 https://kali.org -o /dev/null
curl -s --max-time 15 http://neverssl.com -o /dev/null
curl -s --max-time 15 http://example.com -o /dev/null
curl -s --max-time 15 https://www.example.com -o /dev/null
wait $DPID
sudo chmod 644 $OUT
ls -l $OUT
