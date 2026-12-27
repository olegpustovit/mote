#!/usr/bin/env python3
"""Compare mote's aarch64 Linux ABI to an installed musl C sysroot."""
import argparse
import os
import re
import subprocess as sp
import tempfile
import tomllib
from pathlib import Path

TARGET = "aarch64-unknown-linux-musl"
SYS = Path(__file__).resolve().parents[1] / "crates/mote/src/sys.rs"
FIELDS = {
    "epoll_event": "events u64:data.u64",
    "sigset_t": "",
    "signalfd_siginfo": "signo:ssi_signo rest:ssi_errno",
    "rlimit": "cur:rlim_cur max:rlim_max",
    "sockaddr_in": "family:sin_family port:sin_port addr:sin_addr zero:sin_zero",
    "sockaddr_in6": "family:sin6_family port:sin6_port flow:sin6_flowinfo addr:sin6_addr scope:sin6_scope_id",
    "sockaddr_un": "family:sun_family path:sun_path",
    "sockaddr_storage": "family:ss_family rest:__ss_padding",
    "pollfd": "fd events revents",
    "iovec": "iov_base iov_len",
    "msghdr": "name:msg_name namelen:msg_namelen msg_iov msg_iovlen iovlen_pad:__pad1 control:msg_control "
              "controllen:msg_controllen controllen_pad:__pad2 flags:msg_flags",
}
HEADERS = """#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/signalfd.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("musl_sysroot", type=Path, help="C sysroot containing usr/include")
    parser.add_argument("--qemu", default="qemu-aarch64-static")
    args = parser.parse_args()
    src = SYS.read_text()
    constants = re.findall(r"^pub\(crate\) const (\w+):", src, re.M)
    assert set(FIELDS) == set(re.findall(r"^pub\(crate\) struct (\w+)", src, re.M))
    # mote-files delegates these architecture-specific definitions to the libc crate.
    libc = ("O_RDONLY O_WRONLY O_RDWR O_CREAT O_EXCL O_TRUNC O_NONBLOCK O_NOCTTY O_CLOEXEC O_DIRECTORY O_NOFOLLOW "
            "O_TMPFILE F_DUPFD_CLOEXEC F_GETFD F_SETFD F_GETFL F_SETFL FD_CLOEXEC")
    pairs = [(name, name) for name in constants] + [(f"libc::{name}", name) for name in libc.split()]
    stat = ("st_dev st_ino st_mode st_nlink st_uid st_gid st_rdev st_size st_blksize st_blocks "
            "st_atime:st_atim.tv_sec st_atime_nsec:st_atim.tv_nsec st_mtime:st_mtim.tv_sec "
            "st_mtime_nsec:st_mtim.tv_nsec st_ctime:st_ctim.tv_sec st_ctime_nsec:st_ctim.tv_nsec")
    for rust, fields in [*FIELDS.items(), ("libc::stat", stat)]:
        c = rust if rust == "sigset_t" else "struct " + rust.removeprefix("libc::")
        pairs += [(f"size_of::<{rust}>()", f"sizeof({c})"), (f"align_of::<{rust}>()", f"_Alignof({c})")]
        for field in fields.split():
            a, _, b = field.partition(":")
            pairs.append((f"offset_of!({rust}, {a})", f"offsetof({c}, {b or a})"))

    with tempfile.TemporaryDirectory(prefix="mote-abi-") as temp:
        base = Path(temp)
        version = next(p["version"] for p in tomllib.loads((SYS.parents[3] / "Cargo.lock").read_text())["package"] if p["name"] == "libc")
        rust, c = (base / name for name in ("probe.rs", "probe.c"))
        rust.write_text(src + "\nfn main() {\n" + "".join(f'println!("{{}}", {a});\n' for a, _ in pairs) + "}\n")
        (base / "Cargo.toml").write_text(f'[package]\nname="probe"\nversion="0.0.0"\nedition="2024"\n'
                                          f'[[bin]]\nname="probe"\npath="probe.rs"\n[dependencies]\nlibc="={version}"\n')
        flags = "-A dead_code -C linker-flavor=ld.lld -C link-self-contained=yes -C relocation-model=static -C target-feature=+crt-static"
        env = {**os.environ, "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER": "rust-lld",
               "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_RUSTFLAGS": flags}
        sp.run(["cargo", "build", "--offline", "--target", TARGET, "--target-dir", base / "target"],
               cwd=base, env=env, check=True)
        exe = base / "target" / TARGET / "debug" / "probe"
        values = [int(line) for line in sp.check_output([args.qemu, exe], text=True).splitlines()]
        checks = []
        for (a, b), value in zip(pairs, values, strict=True):
            print(f"{a:<40} {value:>10}  {b}", flush=True)
            checks.append(f'_Static_assert(({b}) == {value}, "{b}");\n')
        c.write_text(HEADERS + "".join(checks))
        sp.run([os.environ.get("CC", "clang"), "--target=aarch64-linux-musl", f"--sysroot={args.musl_sysroot.resolve()}",
                "-fsyntax-only", "-Werror", c], check=True)
    print(f"{len(pairs)} Rust values match aarch64 musl headers")


if __name__ == "__main__":
    main()
