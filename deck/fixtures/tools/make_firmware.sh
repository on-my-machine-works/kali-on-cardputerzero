#!/bin/bash
# Build fixtures/spiflash/firmware.bin deterministically (<= 512 KiB).
# Layout: 0x00000 U-Boot uImage (gzip kernel payload)
#         0x10000 squashfs (xz) root filesystem
#         0x40000 JFFS2 (little endian) config partition
#         padded with 0xFF to 0x60000 (384 KiB)
set -euo pipefail
W=$(mktemp -d)
OUT=${1:-firmware.bin}

# fake kernel: deterministic pseudo text
python3 -c "
import sys
sys.stdout.write(''.join('cz-kernel line %05d: Linux version 6.6.0-cz (builder@kali) #1 SMP PREEMPT\n' % i for i in range(600)))
" > $W/Image
gzip -9 -n -c $W/Image > $W/Image.gz
SOURCE_DATE_EPOCH=1796313600 mkimage -A arm64 -O linux -T kernel -C gzip -a 0x40080000 -e 0x40080000 \
  -n "CZ Linux-6.6.0" -d $W/Image.gz $W/uImage >/dev/null
# rootfs
mkdir -p $W/root/etc $W/root/bin $W/root/www
echo "cz-router" > $W/root/etc/hostname
printf 'root:x:0:0:root:/root:/bin/sh\n' > $W/root/etc/passwd
printf '#!/bin/sh\necho hello\n' > $W/root/bin/hello
python3 -c "print('<html>'+'<p>status</p>'*400+'</html>')" > $W/root/www/index.html
mksquashfs $W/root $W/rootfs.sqfs -comp xz -noappend -all-root -mkfs-time 1796313600 \
  -all-time 1796313600 -no-progress -quiet >/dev/null
# config jffs2
mkdir -p $W/cfg
printf 'wifi_ssid=CORP-IOT\nwifi_psk=changeme\nadmin_user=admin\n' > $W/cfg/nvram.txt
touch -d @1796313600 $W/cfg $W/cfg/nvram.txt
mkfs.jffs2 -l -e 0x10000 -p 0x10000 -r $W/cfg -o $W/cfg.jffs2 2>/dev/null
python3 - "$W" "$OUT" <<'EOF'
import sys
w, out = sys.argv[1], sys.argv[2]
img = bytearray(b"\xff" * 0x60000)
def put(off, path, limit):
    b = open(path, "rb").read()
    assert len(b) <= limit, (path, len(b), limit)
    img[off:off + len(b)] = b
put(0x00000, w + "/uImage", 0x10000)
put(0x10000, w + "/rootfs.sqfs", 0x30000)
put(0x40000, w + "/cfg.jffs2", 0x20000)
open(out, "wb").write(img)
EOF
rm -rf $W
ls -l $OUT
