#!/bin/sh
export PATH=/bin HOME=/root USER=root TERM=vt100
[ -c /dev/null ] || mount -t devtmpfs devtmpfs /dev
mount -t proc proc /proc
mount -t sysfs sysfs /sys
hostname rnqcc
ifconfig lo up
if [ -d /sys/class/net/eth0 ]; then
    ifconfig eth0 10.0.2.15 netmask 255.255.255.0 up
    route add default gw 10.0.2.2
fi
if [ -b /dev/vda ] && [ ! -b /dev/vda1 ]; then
    mount -t ext4 /dev/vda /mnt && echo 'Persistent storage mounted at /mnt'
fi
cd "$HOME"
echo 'rnqcc ARM64 Linux'
echo 'Use sync and poweroff -f when finished.'
exec setsid cttyhack sh -i
