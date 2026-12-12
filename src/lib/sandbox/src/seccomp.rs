//! The seccomp profile of an app (decision 0037): an allowlist, the same
//! for every app, plus `socket()` families by permission. Anything not
//! listed fails with EPERM (a library probing a syscall gets an error,
//! not a kill).

use serde_json::{json, Value};
use matte_app_manifest::Arch;

/// Syscalls every app may make, on every architecture. Derived from
/// crun/podman's default profile, without what needs a capability we
/// never grant, and without: ptrace, process_vm_*, personality,
/// userfaultfd, bpf, perf_event_open, keyrings, the mount family,
/// unshare/setns, io_uring, fanotify, name_to_handle_at/open_by_handle_at,
/// kcmp, quotactl, chroot, and clone with namespace flags (below).
const COMMON: &[&str] = &[
    "accept",
    "accept4",
    "bind",
    "brk",
    "capget",
    "chdir",
    "clock_getres",
    "clock_gettime",
    "clock_nanosleep",
    "close",
    "close_range",
    "connect",
    "copy_file_range",
    "dup",
    "dup3",
    "epoll_create1",
    "epoll_ctl",
    "epoll_pwait",
    "epoll_pwait2",
    "eventfd2",
    "execve",
    "execveat",
    "exit",
    "exit_group",
    "faccessat",
    "faccessat2",
    "fadvise64",
    "fallocate",
    "fchdir",
    "fchmod",
    "fchmodat",
    "fcntl",
    "fdatasync",
    "fgetxattr",
    "flistxattr",
    "flock",
    "fstat",
    "fstatfs",
    "fsync",
    "ftruncate",
    "futex",
    "futex_waitv",
    "getcpu",
    "getcwd",
    "getdents64",
    "getegid",
    "geteuid",
    "getgid",
    "getgroups",
    "getitimer",
    "getpeername",
    "getpgid",
    "getpid",
    "getppid",
    "getpriority",
    "getrandom",
    "getresgid",
    "getresuid",
    "getrlimit",
    "get_robust_list",
    "getrusage",
    "getsid",
    "getsockname",
    "getsockopt",
    "gettid",
    "gettimeofday",
    "getuid",
    "getxattr",
    "inotify_add_watch",
    "inotify_init1",
    "inotify_rm_watch",
    "kill",
    "lgetxattr",
    "linkat",
    "listen",
    "listxattr",
    "llistxattr",
    "lseek",
    "madvise",
    "membarrier",
    "memfd_create",
    "mincore",
    "mkdirat",
    "mlock",
    "mlock2",
    "mmap",
    "mprotect",
    "mremap",
    "msync",
    "munlock",
    "munmap",
    "nanosleep",
    "newfstatat",
    "openat",
    "openat2",
    "pidfd_open",
    "pidfd_send_signal",
    "pipe2",
    "ppoll",
    "prctl",
    "pread64",
    "preadv",
    "preadv2",
    "prlimit64",
    "pselect6",
    "pwrite64",
    "pwritev",
    "pwritev2",
    "read",
    "readahead",
    "readlinkat",
    "readv",
    "recvfrom",
    "recvmmsg",
    "recvmsg",
    "renameat",
    "renameat2",
    "restart_syscall",
    "rseq",
    "rt_sigaction",
    "rt_sigpending",
    "rt_sigprocmask",
    "rt_sigqueueinfo",
    "rt_sigreturn",
    "rt_sigsuspend",
    "rt_sigtimedwait",
    "rt_tgsigqueueinfo",
    "sched_getaffinity",
    "sched_getattr",
    "sched_getparam",
    "sched_get_priority_max",
    "sched_get_priority_min",
    "sched_getscheduler",
    "sched_setaffinity",
    "sched_yield",
    "sendfile",
    "sendmmsg",
    "sendmsg",
    "sendto",
    "setitimer",
    "setpgid",
    "setpriority",
    "set_robust_list",
    "setsid",
    "setsockopt",
    "set_tid_address",
    "shutdown",
    "sigaltstack",
    "signalfd4",
    "splice",
    "statfs",
    "statx",
    "symlinkat",
    "sync_file_range",
    "sysinfo",
    "tee",
    "tgkill",
    "timer_create",
    "timer_delete",
    "timer_getoverrun",
    "timer_gettime",
    "timer_settime",
    "timerfd_create",
    "timerfd_gettime",
    "timerfd_settime",
    "tkill",
    "umask",
    "uname",
    "unlinkat",
    "utimensat",
    "wait4",
    "waitid",
    "write",
    "writev",
];

/// The old x86-64 calls glibc and static binaries still make there.
const X86_64_ONLY: &[&str] = &[
    "access",
    "alarm",
    "arch_prctl",
    "chmod",
    "creat",
    "dup2",
    "epoll_create",
    "epoll_wait",
    "eventfd",
    "fork",
    "futimesat",
    "getdents",
    "getpgrp",
    "inotify_init",
    "link",
    "lstat",
    "mkdir",
    "open",
    "pause",
    "pipe",
    "poll",
    "readlink",
    "rename",
    "rmdir",
    "select",
    "signalfd",
    "stat",
    "symlink",
    "time",
    "unlink",
    "utime",
    "utimes",
    "vfork",
];

const AF_UNIX: u64 = 1;
const AF_INET: u64 = 2;
const AF_INET6: u64 = 10;
const AF_NETLINK: u64 = 16;
const NETLINK_ROUTE: u64 = 0;
const SOCK_RAW: u64 = 3;
const SOCK_STREAM: u64 = 1;
const SOCK_DGRAM: u64 = 2;
/// The type bits of socket()'s second argument (SOCK_NONBLOCK and
/// SOCK_CLOEXEC are above them).
const SOCK_TYPE_MASK: u64 = 0xf;
/// CLONE_NEWNS | NEWCGROUP | NEWUTS | NEWIPC | NEWUSER | NEWPID | NEWNET,
/// as podman's profile.
const CLONE_NAMESPACES: u64 = 0x7E02_0000;
const TIOCSTI: u64 = 0x5412;
const TIOCLINUX: u64 = 0x541C;
const EPERM: u64 = 1;
const ENOSYS: u64 = 38;

fn allow(names: &[&str]) -> Value {
    json!({ "names": names, "action": "SCMP_ACT_ALLOW" })
}

fn arg(index: u32, value: u64, op: &str) -> Value {
    json!({ "index": index, "value": value, "op": op })
}

fn masked(index: u32, mask: u64, value: u64) -> Value {
    json!({ "index": index, "value": mask, "valueTwo": value, "op": "SCMP_CMP_MASKED_EQ" })
}

/// The profile for an app on `arch`, with or without `network`.
pub fn profile(arch: Arch, network: bool) -> Value {
    let mut names: Vec<&str> = COMMON.to_vec();
    if arch == Arch::X86_64 {
        names.extend_from_slice(X86_64_ONLY);
    }
    names.sort_unstable();
    names.dedup();

    let mut rules = vec![allow(&names)];
    // socket(): AF_UNIX always.
    rules.push(
        json!({ "names": ["socket", "socketpair"], "action": "SCMP_ACT_ALLOW",
                       "args": [arg(0, AF_UNIX, "SCMP_CMP_EQ")] }),
    );
    if network {
        for family in [AF_INET, AF_INET6] {
            for kind in [SOCK_STREAM, SOCK_DGRAM] {
                rules.push(json!({ "names": ["socket"], "action": "SCMP_ACT_ALLOW",
                                   "args": [arg(0, family, "SCMP_CMP_EQ"),
                                            masked(1, SOCK_TYPE_MASK, kind)] }));
            }
        }
    }
    // With network, rtnetlink too: getifaddrs() and if_nameindex() ask it
    // for the interfaces and their addresses, which mDNS and other local
    // discovery need. Only NETLINK_ROUTE: uevents, sock_diag, generic
    // netlink stay refused. It can only read: the app shares the host's
    // network namespace, owned by the initial user namespace, and has no
    // capability there, so the kernel refuses every change (EPERM). What
    // it reads, /proc/<pid>/net shows already (decision 0037, known hole).
    if network {
        for kind in [SOCK_RAW, SOCK_DGRAM] {
            rules.push(json!({ "names": ["socket"], "action": "SCMP_ACT_ALLOW",
                               "args": [arg(0, AF_NETLINK, "SCMP_CMP_EQ"),
                                        masked(1, SOCK_TYPE_MASK, kind),
                                        arg(2, NETLINK_ROUTE, "SCMP_CMP_EQ")] }));
        }
    }
    // Any other socket() falls to the default (EPERM): other netlink
    // protocols, AF_NETLINK without network,
    // AF_PACKET, AF_VSOCK, AF_BLUETOOTH, raw sockets. No unconditional rule
    // for socket here: libseccomp would let it decide alone.
    // clone() without namespace flags; clone3's flags are in memory seccomp
    // can't read, so it says "no such call" and glibc falls back to clone.
    rules.push(json!({ "names": ["clone"], "action": "SCMP_ACT_ALLOW",
                       "args": [masked(0, CLONE_NAMESPACES, 0)] }));
    rules.push(json!({ "names": ["clone3"], "action": "SCMP_ACT_ERRNO", "errnoRet": ENOSYS }));
    // ioctl(), but not pushing input into a terminal.
    rules.push(json!({ "names": ["ioctl"], "action": "SCMP_ACT_ALLOW",
                       "args": [arg(1, TIOCSTI, "SCMP_CMP_NE"), arg(1, TIOCLINUX, "SCMP_CMP_NE")] }));

    json!({
        "defaultAction": "SCMP_ACT_ERRNO",
        "defaultErrnoRet": EPERM,
        "architectures": [match arch {
            Arch::X86_64 => "SCMP_ARCH_X86_64",
            Arch::Aarch64 => "SCMP_ARCH_AARCH64",
        }],
        "syscalls": rules,
    })
}

/// Names that must never be allowed, checked by the tests.
pub const NEVER: &[&str] = &[
    "ptrace",
    "process_vm_readv",
    "process_vm_writev",
    "personality",
    "userfaultfd",
    "bpf",
    "perf_event_open",
    "keyctl",
    "add_key",
    "request_key",
    "mount",
    "umount2",
    "pivot_root",
    "unshare",
    "setns",
    "init_module",
    "finit_module",
    "delete_module",
    "kexec_load",
    "kexec_file_load",
    "reboot",
    "swapon",
    "swapoff",
    "chroot",
    "acct",
    "io_uring_setup",
    "io_uring_enter",
    "io_uring_register",
    "open_by_handle_at",
    "name_to_handle_at",
    "fanotify_init",
    "quotactl",
    "kcmp",
    "mknod",
    "mknodat",
    "setuid",
    "setgid",
    "setreuid",
    "setregid",
    "setresuid",
    "setresgid",
    "setgroups",
    "fsopen",
    "fsmount",
    "move_mount",
    "open_tree",
    "mount_setattr",
    "settimeofday",
    "clock_settime",
    "clock_adjtime",
    "adjtimex",
    "sethostname",
    "setdomainname",
    "iopl",
    "ioperm",
    "syslog",
    "lookup_dcookie",
    "vhangup",
    "nfsservctl",
    "landlock_create_ruleset",
    "seccomp",
];
