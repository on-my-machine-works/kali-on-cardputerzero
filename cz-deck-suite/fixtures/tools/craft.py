#!/usr/bin/env python3
"""Craft deterministic Ethernet frames for cz-deck-suite fixtures.

usage: craft.py passive OUT.pcap
       craft.py crafted OUT.pcap BASE_EPOCH
"""
import struct
import sys

from scapy.all import (ARP, BOOTP, DHCP, DNS, DNSQR, IP, IPv6, LLC, SNAP, STP,
                       UDP, Dot1Q, Dot3, Ether, Raw, wrpcap)

SW_MAC = "00:1a:2b:3c:4d:00"       # core-sw1 chassis
SW_PORT_MAC = "00:1a:2b:3c:4d:18"  # Gi1/0/24 port MAC
GW_MAC = "00:1a:2b:3c:4d:01"       # 10.0.20.1 gateway SVI
HOST15_MAC = "3c:22:fb:11:22:33"   # 10.0.20.15
HOST15_EVIL = "de:ad:be:ef:00:15"  # second claimant of 10.0.20.15
HOST307_MAC = "00:50:56:aa:30:07"  # 10.0.30.7
ME_MAC = "52:54:00:f6:8a:7a"       # the CardputerZero (us)
BCAST = "ff:ff:ff:ff:ff:ff"


# ---------------------------------------------------------------- LLDP
def tlv(t, payload):
    return struct.pack("!H", (t << 9) | len(payload)) + payload


def mac_bytes(m):
    return bytes(int(x, 16) for x in m.split(":"))


def lldp_frame():
    p = b""
    p += tlv(1, b"\x04" + mac_bytes(SW_MAC))            # chassis id, subtype 4 MAC
    p += tlv(2, b"\x05" + b"Gi1/0/24")                   # port id, subtype 5 ifname
    p += tlv(3, struct.pack("!H", 120))                  # TTL
    p += tlv(4, b"GigabitEthernet1/0/24")                # port description
    p += tlv(5, b"core-sw1.corp.lan")                    # system name
    p += tlv(6, b"Cisco IOS Software [Everest], Catalyst L3 Switch Software "
                b"(CAT3K_CAA-UNIVERSALK9-M), Version 16.6.4, RELEASE SOFTWARE (fc3)")
    caps = 0x0004 | 0x0010                               # bridge + router
    p += tlv(7, struct.pack("!HH", caps, caps))
    # mgmt address: len(1+4)=5, subtype 1 IPv4, addr, ifsubtype 2 ifIndex, ifnum, oid len 0
    p += tlv(8, bytes([5, 1]) + bytes([10, 0, 20, 2]) + b"\x02" + struct.pack("!I", 20) + b"\x00")
    # IEEE 802.1 port VLAN ID (OUI 00-80-C2 subtype 1)
    p += tlv(127, b"\x00\x80\xc2\x01" + struct.pack("!H", 20))
    # IEEE 802.1 VLAN name (subtype 3): vid 20 "DATA"
    p += tlv(127, b"\x00\x80\xc2\x03" + struct.pack("!H", 20) + bytes([4]) + b"DATA")
    # LLDP-MED capabilities (OUI 00-12-BB subtype 1): caps 0x000f, device type 4 (net connectivity)
    p += tlv(127, b"\x00\x12\xbb\x01" + struct.pack("!H", 0x000F) + b"\x04")
    # LLDP-MED network policy (subtype 2): app 1 voice, U=0 T=1 X=0 VLAN 120 prio 5 DSCP 46
    pol = (0 << 23) | (1 << 22) | (0 << 21) | (120 << 9) | (5 << 6) | 46
    p += tlv(127, b"\x00\x12\xbb\x02" + b"\x01" + pol.to_bytes(3, "big"))
    p += tlv(0, b"")                                     # end
    return Ether(dst="01:80:c2:00:00:0e", src=SW_PORT_MAC, type=0x88CC) / Raw(p)


# ---------------------------------------------------------------- CDP
def inet_cksum(data):
    if len(data) % 2:
        data += b"\x00"
    s = sum(struct.unpack("!%dH" % (len(data) // 2), data))
    while s >> 16:
        s = (s & 0xFFFF) + (s >> 16)
    return (~s) & 0xFFFF


def ctlv(t, payload):
    return struct.pack("!HH", t, len(payload) + 4) + payload


def cdp_addr(ip):
    # count=1, proto type 1 (NLPID), proto len 1, proto 0xcc (IP), addr len 4
    return struct.pack("!I", 1) + b"\x01\x01\xcc" + struct.pack("!H", 4) + bytes(int(x) for x in ip.split("."))


def cdp_frame():
    body = b""
    body += ctlv(0x0001, b"core-sw1")
    body += ctlv(0x0002, cdp_addr("10.0.20.2"))
    body += ctlv(0x0003, b"GigabitEthernet1/0/24")
    body += ctlv(0x0004, struct.pack("!I", 0x00000029))  # router + switch + IGMP
    body += ctlv(0x0005, b"Cisco IOS Software [Everest], Catalyst L3 Switch Software "
                         b"(CAT3K_CAA-UNIVERSALK9-M), Version 16.6.4, RELEASE SOFTWARE (fc3)")
    body += ctlv(0x0006, b"cisco WS-C3850-48P")
    body += ctlv(0x0009, b"CORP")                        # VTP domain
    body += ctlv(0x000A, struct.pack("!H", 20))          # native VLAN
    body += ctlv(0x000B, b"\x01")                        # duplex full
    body += ctlv(0x000E, b"\x01" + struct.pack("!H", 120))  # VoIP VLAN reply (appliance)
    body += ctlv(0x0016, cdp_addr("10.0.20.2"))          # mgmt address
    hdr = struct.pack("!BBH", 2, 180, 0)
    ck = inet_cksum(hdr + body)
    pkt = struct.pack("!BBH", 2, 180, ck) + body
    return (Dot3(dst="01:00:0c:cc:cc:cc", src=SW_PORT_MAC)
            / LLC(dsap=0xAA, ssap=0xAA, ctrl=3) / SNAP(OUI=0x00000C, code=0x2000) / Raw(pkt))


# ---------------------------------------------------------------- EAPOL
def eapol_frame():
    eap = struct.pack("!BBHB", 1, 1, 5, 1)               # code Request, id 1, len 5, type Identity
    eapol = struct.pack("!BBH", 2, 0, len(eap)) + eap    # v2, EAP-Packet
    return Ether(dst="01:80:c2:00:00:03", src=SW_PORT_MAC, type=0x888E) / Raw(eapol)


# ---------------------------------------------------------------- STP/RSTP
def rstp_frame():
    stp = STP(proto=0, version=2, bpdutype=0x02, bpduflags=0x3C,
              rootid=24596, rootmac=SW_MAC, pathcost=0,
              bridgeid=24596, bridgemac=SW_MAC, portid=0x8018,
              age=0, maxage=20, hellotime=2, fwddelay=15)
    return (Dot3(dst="01:80:c2:00:00:00", src=SW_PORT_MAC)
            / LLC(dsap=0x42, ssap=0x42, ctrl=3) / stp / Raw(b"\x00"))  # version1 length = 0


# ---------------------------------------------------------------- ARP
def arp_req(smac, sip, tip, vlan=None):
    e = Ether(dst=BCAST, src=smac)
    a = ARP(op=1, hwsrc=smac, psrc=sip, hwdst="00:00:00:00:00:00", pdst=tip)
    return e / Dot1Q(vlan=vlan) / a if vlan else e / a


def arp_rep(smac, sip, dmac, dip):
    return Ether(dst=dmac, src=smac) / ARP(op=2, hwsrc=smac, psrc=sip, hwdst=dmac, pdst=dip)


def garp(smac, ip):
    return Ether(dst=BCAST, src=smac) / ARP(op=1, hwsrc=smac, psrc=ip, hwdst="00:00:00:00:00:00", pdst=ip)


# ---------------------------------------------------------------- DHCP
CLIENT_MAC = ME_MAC


def dhcp(msgtype, xid=0x5A17C0DE):
    return (Ether(dst=BCAST, src=GW_MAC)
            / IP(src="10.0.20.1", dst="255.255.255.255", ttl=64)
            / UDP(sport=67, dport=68)
            / BOOTP(op=2, xid=xid, yiaddr="10.0.20.77", siaddr="10.0.20.1",
                    chaddr=mac_bytes(CLIENT_MAC) + b"\x00" * 10)
            / DHCP(options=[("message-type", msgtype), ("server_id", "10.0.20.1"),
                            ("lease_time", 86400), ("subnet_mask", "255.255.255.0"),
                            ("router", "10.0.20.1"), ("name_server", "10.0.20.1"),
                            ("domain", b"corp.lan"), "end"]))


# ---------------------------------------------------------------- mDNS / LLMNR
def mdns_v4(name, qtype, src_mac, src_ip):
    return (Ether(dst="01:00:5e:00:00:fb", src=src_mac)
            / IP(src=src_ip, dst="224.0.0.251", ttl=255)
            / UDP(sport=5353, dport=5353)
            / DNS(id=0, rd=0, qd=DNSQR(qname=name, qtype=qtype)))


def mdns_v6(name, qtype, src_mac, src_ip6):
    return (Ether(dst="33:33:00:00:00:fb", src=src_mac)
            / IPv6(src=src_ip6, dst="ff02::fb", hlim=255)
            / UDP(sport=5353, dport=5353)
            / DNS(id=0, rd=0, qd=DNSQR(qname=name, qtype=qtype)))


def llmnr(name, src_mac, src_ip):
    return (Ether(dst="01:00:5e:00:00:fc", src=src_mac)
            / IP(src=src_ip, dst="224.0.0.252", ttl=1)
            / UDP(sport=54011, dport=5355)
            / DNS(id=0x7c21, rd=0, qd=DNSQR(qname=name, qtype="A")))


def passive():
    frames = [
        lldp_frame(),
        cdp_frame(),
        eapol_frame(),
        rstp_frame(),
        arp_req(GW_MAC, "10.0.20.1", "10.0.20.15"),
        arp_rep(HOST15_MAC, "10.0.20.15", GW_MAC, "10.0.20.1"),
        arp_req(GW_MAC, "10.0.20.1", "10.0.20.77", vlan=20),
        arp_req(HOST307_MAC, "10.0.30.7", "10.0.30.1", vlan=30),
        arp_req(HOST15_MAC, "10.0.20.15", "10.0.20.1"),
        arp_rep(GW_MAC, "10.0.20.1", HOST15_MAC, "10.0.20.15"),
        arp_req(HOST307_MAC, "10.0.30.7", "10.0.30.1"),
        dhcp("offer"),
        rstp_frame(),
        lldp_frame(),
    ]
    return frames, 1796313600.0  # 2026-12-04 00:00:00 UTC, fixed for determinism


def crafted():
    frames = [
        mdns_v4("printer.local", "A", HOST15_MAC, "10.0.20.15"),
        mdns_v4("_ipp._tcp.local", "PTR", HOST15_MAC, "10.0.20.15"),
        mdns_v6("_ipp._tcp.local", "PTR", HOST15_MAC, "fe80::3e22:fbff:fe11:2233"),
        llmnr("fileserver", HOST15_MAC, "10.0.20.15"),
        garp("00:11:22:33:44:55", "10.0.20.50"),
        arp_rep(HOST15_MAC, "10.0.20.15", GW_MAC, "10.0.20.1"),
        arp_rep(HOST15_EVIL, "10.0.20.15", GW_MAC, "10.0.20.1"),   # same IP, different MAC
        dhcp("ack"),
    ]
    return frames, None


def main():
    mode, out = sys.argv[1], sys.argv[2]
    if mode == "passive":
        frames, base = passive()
    else:
        frames, _ = crafted()
        base = float(sys.argv[3])
    for i, f in enumerate(frames):
        f.time = base + i * 0.5
    wrpcap(out, frames)
    print("wrote %d frames to %s" % (len(frames), out))


if __name__ == "__main__":
    main()
