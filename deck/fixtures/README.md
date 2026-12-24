# CLI Fixtures (`CZ_FIXTURE_DIR`)

Recorded outputs from real Kali/Linux CLI tools (and real tools run over crafted
pcaps/firmware images for hardware/L2 frames) so `cargo test --workspace` runs
100% offline and deterministically without root or network privileges.

| Directory | Contents | Source |
|---|---|---|
| `runner/` | `echo.txt` | Text fixture for `cz-runner` replay tests |
| `lookglass/` | `dig_kali.org.txt` and `dig_cz-deck.invalid.txt` (7-type multi-query, NOERROR and NXDOMAIN), `dig_kali.org_{A,AAAA,MX,NS,TXT,SOA}.txt`, `dig_kali.org_A_comments.txt`, `dig_www.github.com_CNAME.txt`, `dig_nxdomain.txt`, `dig_doesnotexist.kali.org_A_nodata.txt`, `mtr_kali.org.json`, `mtr_raw_kali.org.txt`, `curl_head_kali.org.txt`, `openssl_kali.org.txt`, `openssl_x509_kali.org.txt` | Real `dig`, `mtr`, `curl -sSIL`, `openssl s_client`/`x509` |
| `jack/` | `ip_link_eth0.json`, `ip_addr.json`, `passive.pcap`, `tshark_ek_passive.jsonl`, `guard.txt`/`dumpcap.txt` (silent), `lease.txt` | Real `ip -j` + real `tshark -r passive.pcap -T ek` over crafted LLDP/CDP/EAPOL/802.1Q/STP/ARP/DHCP pcap |
| `netmap/` | `nmap_sn.xml`, `nmap_sn_progress.xml`, `nmap_F.xml`, `nmap_F_progress.xml`, `nmap_sV.xml`, `nmap_F_10.0.20.0_24.xml` (current), `nmap_F_10.0.20.0_24_prev.xml` (baseline) | Real `nmap -oX - --stats-every 1s` on localhost + two baseline-diff scans derived from the same nmap XML schema. Apps resolve `nmap_<preset>_<target with / as _>.xml` |
| `pktlens/` | `capture.pcapng`, `crafted.pcap`, `dumpcap_ring.txt` (dumpcap prints nothing), `tshark_ek_fields.jsonl`, `tshark_ek_fields_ext.jsonl`, `tshark_ek_fields_crafted.jsonl` | Real `dumpcap` + `tshark -T ek -e ...` over live DNS/TLS/HTTP traffic and crafted mDNS/LLMNR/ARP-anomaly/DHCP frames |
| `spiflash/` | `flashrom_probe.txt`, `flashrom_probe_none.txt`, `flashrom_probe_badchip.txt`, `flashrom_flash_name.txt`, `flashrom_read.txt`, `firmware.bin`, `binwalk.txt`, `binwalk_csv.txt` | Real `flashrom -p dummy:emulate=W25Q128FV` + real `binwalk` over crafted 384 KiB uImage/gzip/SquashFS/JFFS2 image |
| `spiflash/` | `flashrom_probe_unknown.txt` | Real `flashrom` on `/dev/spidev0.1`, with a Cap LoRa-1262 on the header |
| `wardrive/` | `iw_scan.txt`, `bt_objects.json`, `gpsd.jsonl`, `hcxnmealog.tsv` | Sample output of `iw`, BlueZ over D-Bus, `gpsd`, and `hcxnmealog`, with invented networks and positions |
| `loramon/`, `nfc/`, `subghz/` | `sample_frames.json`, `sample_ntag215.nfc`, `sample_felica.nfc`, `sample_sweep.json` | Invented examples of the app data. No test reads them at this time |
| `tools/` | `craft.py`, `capture.sh`, `run_nmap.sh`, `make_firmware.sh` | Reproducible scripts used to generate crafted inputs |
