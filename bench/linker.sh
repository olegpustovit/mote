#!/bin/sh
# Keep the C compiler driver and let it find the system linker on hosts without lld.
if command -v ld.lld >/dev/null 2>&1; then
    set -- -fuse-ld=lld "$@"
fi
exec cc "$@"
