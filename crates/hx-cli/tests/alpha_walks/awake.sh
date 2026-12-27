#!/bin/sh
# Stands in for `systemd-inhibit`: it starts what comes after its options, and holds no lock.
while [ "${1#--}" != "$1" ]; do shift; done
"$@"
