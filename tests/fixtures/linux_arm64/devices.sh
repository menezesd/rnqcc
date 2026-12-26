#!/bin/sh
set -e
/bin/busybox mount -t devtmpfs devtmpfs /dev
/bin/busybox mount -t proc proc /proc
/bin/busybox mount -t sysfs sysfs /sys

/bin/busybox mount -t ext4 /dev/vda /mnt
echo rnqcc > /mnt/probe
/bin/busybox umount /mnt
/bin/busybox mount -t ext4 /dev/vda /mnt
test "$(/bin/busybox cat /mnt/probe)" = rnqcc
/bin/busybox umount /mnt
echo "PASS ext4"

/bin/busybox ifconfig eth0 10.0.2.15 netmask 255.255.255.0 up
/bin/busybox ping -c 1 -W 3 10.0.2.2
echo "READY tcp"
test "$(echo rnqcc | /bin/busybox nc 10.0.2.2 "$test_port")" = acknowledged
echo "PASS network"

test -c /dev/dri/card0
test -c /dev/fb0
test "$(/bin/busybox cat /sys/class/graphics/fb0/name)" = virtio_gpudrmfb
/bin/busybox dd if=/dev/zero of=/dev/fb0 bs=4096 count=1
echo "PASS framebuffer"

# USB enumeration is asynchronous. Open evdev before asking QEMU for a key.
for attempt in 1 2 3 4 5; do
    test ! -c /dev/input/event0 || break
    /bin/busybox sleep 1
done
test "$(/bin/busybox cat /sys/class/input/event0/device/name)" = "QEMU QEMU USB Keyboard"
exec 3</dev/input/event0
echo "READY keyboard"
/bin/busybox dd bs=24 count=1 <&3 > /key
exec 3<&-
test -s /key
echo "PASS keyboard"
echo "READY shell"
exec /bin/sh -i
