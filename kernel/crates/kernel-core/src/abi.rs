//! Linux `AArch64` userspace ABI constants, syscall numbers, and `#[repr(C)]` structures.

/// `AArch64` Linux error numbers (returned negated in `x0`).
pub mod errno {
    pub const EPERM: i64 = 1;
    pub const ENOENT: i64 = 2;
    pub const ESRCH: i64 = 3;
    pub const EINTR: i64 = 4;
    pub const EIO: i64 = 5;
    pub const ENXIO: i64 = 6;
    pub const E2BIG: i64 = 7;
    pub const ENOEXEC: i64 = 8;
    pub const EBADF: i64 = 9;
    pub const ECHILD: i64 = 10;
    pub const EAGAIN: i64 = 11;
    pub const ENOMEM: i64 = 12;
    pub const EACCES: i64 = 13;
    pub const EFAULT: i64 = 14;
    pub const ENOTBLK: i64 = 15;
    pub const EBUSY: i64 = 16;
    pub const EEXIST: i64 = 17;
    pub const EXDEV: i64 = 18;
    pub const ENODEV: i64 = 19;
    pub const ENOTDIR: i64 = 20;
    pub const EISDIR: i64 = 21;
    pub const EINVAL: i64 = 22;
    pub const ENFILE: i64 = 23;
    pub const EMFILE: i64 = 24;
    pub const ENOTTY: i64 = 25;
    pub const EFBIG: i64 = 27;
    pub const ENOSPC: i64 = 28;
    pub const ESPIPE: i64 = 29;
    pub const EROFS: i64 = 30;
    pub const EPIPE: i64 = 32;
    pub const EMLINK: i64 = 31;
    pub const ERANGE: i64 = 34;
    pub const EDEADLK: i64 = 35;
    pub const ENAMETOOLONG: i64 = 36;
    pub const ENOSYS: i64 = 38;
    pub const ENOTEMPTY: i64 = 39;
    pub const ELOOP: i64 = 40;
    pub const EBADMSG: i64 = 74;
    pub const EOVERFLOW: i64 = 75;
    pub const ENOTSOCK: i64 = 88;
    pub const EOPNOTSUPP: i64 = 95;
    pub const ENOPROTOOPT: i64 = 92;
    pub const EPROTONOSUPPORT: i64 = 93;
    pub const EAFNOSUPPORT: i64 = 97;
    pub const EADDRINUSE: i64 = 98;
    pub const ENETUNREACH: i64 = 101;
    pub const ECONNRESET: i64 = 104;
    pub const ENOBUFS: i64 = 105;
    pub const EISCONN: i64 = 106;
    pub const ENOTCONN: i64 = 107;
    pub const ETOOMANYREFS: i64 = 109;
    pub const ETIMEDOUT: i64 = 110;
    pub const ECONNREFUSED: i64 = 111;
    pub const EINPROGRESS: i64 = 115;
    pub const EUCLEAN: i64 = 117;
}

/// Linux `AArch64` (asm-generic) syscall numbers passed in register `x8`.
pub mod nr {
    pub const GETCWD: u64 = 17;
    pub const EVENTFD2: u64 = 19;
    pub const EPOLL_CREATE1: u64 = 20;
    pub const EPOLL_CTL: u64 = 21;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const DUP: u64 = 23;
    pub const DUP3: u64 = 24;
    pub const FCNTL: u64 = 25;
    pub const IOCTL: u64 = 29;
    pub const FLOCK: u64 = 32;
    pub const MKNODAT: u64 = 33;
    pub const MKDIRAT: u64 = 34;
    pub const UNLINKAT: u64 = 35;
    pub const SYMLINKAT: u64 = 36;
    pub const LINKAT: u64 = 37;
    pub const RENAMEAT: u64 = 38;
    pub const UMOUNT2: u64 = 39;
    pub const MOUNT: u64 = 40;
    pub const PIVOT_ROOT: u64 = 41;
    pub const STATFS: u64 = 43;
    pub const FSTATFS: u64 = 44;
    pub const TRUNCATE: u64 = 45;
    pub const FTRUNCATE: u64 = 46;
    pub const FALLOCATE: u64 = 47;
    pub const FACCESSAT: u64 = 48;
    pub const CHDIR: u64 = 49;
    pub const FCHDIR: u64 = 50;
    pub const CHROOT: u64 = 51;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const FCHOWN: u64 = 55;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const PIPE2: u64 = 59;
    pub const GETDENTS64: u64 = 61;
    pub const LSEEK: u64 = 62;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const READV: u64 = 65;
    pub const WRITEV: u64 = 66;
    pub const PREAD64: u64 = 67;
    pub const PWRITE64: u64 = 68;
    pub const PREADV: u64 = 69;
    pub const PWRITEV: u64 = 70;
    pub const PSELECT6: u64 = 72;
    pub const PPOLL: u64 = 73;
    pub const SPLICE: u64 = 76;
    pub const READLINKAT: u64 = 78;
    pub const NEWFSTATAT: u64 = 79;
    pub const FSTAT: u64 = 80;
    pub const SYNC: u64 = 81;
    pub const FSYNC: u64 = 82;
    pub const FDATASYNC: u64 = 83;
    pub const UTIMENSAT: u64 = 88;
    pub const SYNCFS: u64 = 267;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const WAITID: u64 = 95;
    pub const RT_TGSIGQUEUEINFO: u64 = 240;
    pub const SET_TID_ADDRESS: u64 = 96;
    pub const FUTEX: u64 = 98;
    pub const SET_ROBUST_LIST: u64 = 99;
    pub const NANOSLEEP: u64 = 101;
    pub const GETITIMER: u64 = 102;
    pub const SETITIMER: u64 = 103;
    pub const TIMER_CREATE: u64 = 107;
    pub const TIMER_GETTIME: u64 = 108;
    pub const TIMER_GETOVERRUN: u64 = 109;
    pub const TIMER_SETTIME: u64 = 110;
    pub const TIMER_DELETE: u64 = 111;
    pub const CLOCK_SETTIME: u64 = 112;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const CLOCK_GETRES: u64 = 114;
    pub const CLOCK_NANOSLEEP: u64 = 115;
    pub const SCHED_SETPARAM: u64 = 118;
    pub const SCHED_SETSCHEDULER: u64 = 119;
    pub const SCHED_GETSCHEDULER: u64 = 120;
    pub const SCHED_GETPARAM: u64 = 121;
    pub const SCHED_GETAFFINITY: u64 = 123;
    pub const SCHED_YIELD: u64 = 124;
    pub const SCHED_GET_PRIORITY_MAX: u64 = 125;
    pub const SCHED_GET_PRIORITY_MIN: u64 = 126;
    pub const SCHED_RR_GET_INTERVAL: u64 = 127;
    pub const KILL: u64 = 129;
    pub const TKILL: u64 = 130;
    pub const TGKILL: u64 = 131;
    pub const SIGALTSTACK: u64 = 132;
    pub const RT_SIGSUSPEND: u64 = 133;
    pub const RT_SIGACTION: u64 = 134;
    pub const RT_SIGPROCMASK: u64 = 135;
    pub const RT_SIGPENDING: u64 = 136;
    pub const RT_SIGTIMEDWAIT: u64 = 137;
    pub const RT_SIGQUEUEINFO: u64 = 138;
    pub const RT_SIGRETURN: u64 = 139;
    pub const SETPRIORITY: u64 = 140;
    pub const GETPRIORITY: u64 = 141;
    pub const REBOOT: u64 = 142;
    pub const SETREGID: u64 = 143;
    pub const SETGID: u64 = 144;
    pub const SETREUID: u64 = 145;
    pub const SETUID: u64 = 146;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const SETFSUID: u64 = 151;
    pub const SETFSGID: u64 = 152;
    pub const SETPGID: u64 = 154;
    pub const TIMES: u64 = 153;
    pub const GETPGID: u64 = 155;
    pub const SETSID: u64 = 157;
    pub const GETGROUPS: u64 = 158;
    pub const SETGROUPS: u64 = 159;
    pub const UNAME: u64 = 160;
    pub const GETRUSAGE: u64 = 165;
    pub const UMASK: u64 = 166;
    pub const PRCTL: u64 = 167;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETGID: u64 = 176;
    pub const GETEGID: u64 = 177;
    pub const GETTID: u64 = 178;
    pub const SYSINFO: u64 = 179;
    pub const SOCKET: u64 = 198;
    pub const SOCKETPAIR: u64 = 199;
    pub const BIND: u64 = 200;
    pub const LISTEN: u64 = 201;
    pub const ACCEPT: u64 = 202;
    pub const CONNECT: u64 = 203;
    pub const GETSOCKNAME: u64 = 204;
    pub const GETPEERNAME: u64 = 205;
    pub const SENDTO: u64 = 206;
    pub const RECVFROM: u64 = 207;
    pub const SETSOCKOPT: u64 = 208;
    pub const GETSOCKOPT: u64 = 209;
    pub const SHUTDOWN: u64 = 210;
    pub const SENDMSG: u64 = 211;
    pub const RECVMSG: u64 = 212;
    pub const BRK: u64 = 214;
    pub const MUNMAP: u64 = 215;
    pub const MREMAP: u64 = 216;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const FADVISE64: u64 = 223;
    pub const SWAPON: u64 = 224;
    pub const SWAPOFF: u64 = 225;
    pub const MPROTECT: u64 = 226;
    pub const MLOCK: u64 = 228;
    pub const MUNLOCK: u64 = 229;
    pub const MADVISE: u64 = 233;
    pub const ACCEPT4: u64 = 242;
    pub const RECVMMSG: u64 = 243;
    pub const WAIT4: u64 = 260;
    pub const PRLIMIT64: u64 = 261;
    pub const SENDMMSG: u64 = 269;
    pub const RENAMEAT2: u64 = 276;
    pub const GETRANDOM: u64 = 278;
    pub const COPY_FILE_RANGE: u64 = 285;
    pub const STATX: u64 = 291;
    pub const PIDFD_OPEN: u64 = 434;
    pub const FACCESSAT2: u64 = 439;
}

/// ELF auxiliary vector (`auxv`) entry types.
pub mod auxv {
    pub const AT_NULL: u64 = 0;
    pub const AT_PHDR: u64 = 3;
    pub const AT_PHENT: u64 = 4;
    pub const AT_PHNUM: u64 = 5;
    pub const AT_PAGESZ: u64 = 6;
    pub const AT_ENTRY: u64 = 9;
    pub const AT_UID: u64 = 11;
    pub const AT_EUID: u64 = 12;
    pub const AT_GID: u64 = 13;
    pub const AT_EGID: u64 = 14;
    pub const AT_SECURE: u64 = 23;
    pub const AT_RANDOM: u64 = 25;
}

/// `mmap` / `mprotect` memory protection bits.
pub mod prot {
    pub const READ: u64 = 0x1;
    pub const WRITE: u64 = 0x2;
    pub const EXEC: u64 = 0x4;
}

/// `mmap` flags.
pub mod map_flags {
    pub const TYPE_MASK: u64 = 0x0f;
    pub const SHARED: u64 = 0x01;
    pub const PRIVATE: u64 = 0x02;
    pub const SHARED_VALIDATE: u64 = 0x03;
    pub const FIXED: u64 = 0x10;
    pub const ANONYMOUS: u64 = 0x20;
    pub const GROWSDOWN: u64 = 0x0100;
    pub const DENYWRITE: u64 = 0x0800;
    pub const EXECUTABLE: u64 = 0x1000;
    pub const NORESERVE: u64 = 0x4000;
    pub const POPULATE: u64 = 0x8000;
    pub const NONBLOCK: u64 = 0x0001_0000;
    pub const STACK: u64 = 0x0002_0000;
    pub const FIXED_NOREPLACE: u64 = 0x10_0000;
}

/// `mremap` flags.
pub mod mremap {
    pub const MAYMOVE: u64 = 1;
    pub const FIXED: u64 = 2;
    pub const DONTUNMAP: u64 = 4;
}

/// `madvise` advice values (Linux numbering).
pub mod madv {
    pub const NORMAL: u64 = 0;
    pub const RANDOM: u64 = 1;
    pub const SEQUENTIAL: u64 = 2;
    pub const WILLNEED: u64 = 3;
    pub const DONTNEED: u64 = 4;
    pub const FREE: u64 = 8;
}

/// `AArch64` `openat` flags (matching `musl/b64/aarch64`).
pub mod open_flags {
    pub const AT_FDCWD: i32 = -100;
    pub const AT_REMOVEDIR: u32 = 0x200;
    pub const AT_SYMLINK_FOLLOW: u32 = 0x400;
    pub const O_ACCMODE: u32 = 0x3;
    pub const O_RDONLY: u32 = 0;
    pub const O_WRONLY: u32 = 1;
    pub const O_RDWR: u32 = 2;
    pub const O_CREAT: u32 = 64;
    pub const O_EXCL: u32 = 128;
    pub const O_TRUNC: u32 = 512;
    pub const O_APPEND: u32 = 1024;
    pub const O_NONBLOCK: u32 = 2048;
    pub const O_DSYNC: u32 = 0x1000;
    pub const O_DIRECTORY: u32 = 0x4000;
    pub const O_CLOEXEC: u32 = 0x80000;
    pub const O_PATH: u32 = 0x0020_0000;
}

/// Linux mount and unmount flags.
pub mod mount_flags {
    pub const MS_RDONLY: u64 = 1;
    pub const MS_NOSUID: u64 = 2;
    pub const MS_NODEV: u64 = 4;
    pub const MS_NOEXEC: u64 = 8;
    pub const MS_REMOUNT: u64 = 32;
    pub const MS_NOATIME: u64 = 1024;
    pub const MS_BIND: u64 = 4096;
    pub const MS_MOVE: u64 = 8192;
    pub const MS_REC: u64 = 16384;
    pub const MS_SILENT: u64 = 32768;
    pub const MS_UNBINDABLE: u64 = 1 << 17;
    pub const MS_PRIVATE: u64 = 1 << 18;
    pub const MS_SLAVE: u64 = 1 << 19;
    pub const MS_SHARED: u64 = 1 << 20;
    pub const MS_RELATIME: u64 = 1 << 21;
    pub const MNT_FORCE: u64 = 1;
    pub const MNT_DETACH: u64 = 2;
}

/// POSIX file type mode bits (`S_IFMT` and friends).
pub mod file_mode {
    pub const S_IFMT: u32 = 0o170_000;
    pub const S_IFSOCK: u32 = 0o140_000;
    pub const S_IFLNK: u32 = 0o120_000;
    pub const S_IFREG: u32 = 0o100_000;
    pub const S_IFDIR: u32 = 0o040_000;
    pub const S_IFBLK: u32 = 0o060_000;
    pub const S_IFCHR: u32 = 0o020_000;
    pub const S_IFIFO: u32 = 0o010_000;
}

/// `getdents64` `d_type` constants.
pub mod d_type {
    pub const DT_UNKNOWN: u8 = 0;
    pub const DT_FIFO: u8 = 1;
    pub const DT_CHR: u8 = 2;
    pub const DT_DIR: u8 = 4;
    pub const DT_BLK: u8 = 6;
    pub const DT_REG: u8 = 8;
    pub const DT_LNK: u8 = 10;
    pub const DT_SOCK: u8 = 12;
}

/// `fcntl` commands and descriptor flags.
pub mod fcntl {
    pub const F_DUPFD: u64 = 0;
    pub const F_GETFD: u64 = 1;
    pub const F_SETFD: u64 = 2;
    pub const F_GETFL: u64 = 3;
    pub const F_SETFL: u64 = 4;
    pub const F_GETLK: u64 = 5;
    pub const F_SETLK: u64 = 6;
    pub const F_SETLKW: u64 = 7;
    pub const F_OFD_GETLK: u64 = 36;
    pub const F_OFD_SETLK: u64 = 37;
    pub const F_OFD_SETLKW: u64 = 38;
    pub const F_DUPFD_CLOEXEC: u64 = 1030;
    pub const FD_CLOEXEC: u32 = 1;
    pub const F_RDLCK: i16 = 0;
    pub const F_WRLCK: i16 = 1;
    pub const F_UNLCK: i16 = 2;
}

/// BSD `flock(2)` operation flags.
pub mod flock_op {
    pub const LOCK_SH: u32 = 1;
    pub const LOCK_EX: u32 = 2;
    pub const LOCK_NB: u32 = 4;
    pub const LOCK_UN: u32 = 8;
}

/// Linux `AArch64` `struct flock` (32 bytes, matching `musl/b64/aarch64`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flock {
    pub l_type: i16,
    pub l_whence: i16,
    pub l_start: i64,
    pub l_len: i64,
    pub l_pid: i32,
}

/// `lseek` whence values.
pub mod seek {
    pub const SEEK_SET: u64 = 0;
    pub const SEEK_CUR: u64 = 1;
    pub const SEEK_END: u64 = 2;
}

/// Socket domain/type constants.
pub mod sock {
    pub const AF_UNIX: u64 = 1;
    pub const AF_INET: u64 = 2;
    pub const SOCK_STREAM: u64 = 1;
    pub const SOCK_DGRAM: u64 = 2;
    pub const SOCK_SEQPACKET: u64 = 5;
    pub const SOCK_NONBLOCK: u64 = 0o4000;
    pub const SOCK_CLOEXEC: u64 = 0o200_0000;
    pub const SOL_SOCKET: u64 = 1;
    pub const SO_REUSEADDR: u64 = 2;
    pub const SO_ERROR: u64 = 4;
    pub const SO_SNDBUF: u64 = 7;
    pub const SO_RCVBUF: u64 = 8;
    pub const SO_PASSCRED: u64 = 16;
    pub const SO_PEERCRED: u64 = 17;
    pub const SO_RCVTIMEO: u64 = 20;
    pub const SO_SNDTIMEO: u64 = 21;
    pub const SCM_RIGHTS: i32 = 1;
    pub const SCM_CREDENTIALS: i32 = 2;
    pub const MSG_CTRUNC: i32 = 0x8;
    pub const MSG_TRUNC: i32 = 0x20;
    pub const MSG_DONTWAIT: u64 = 0x40;
    pub const MSG_WAITFORONE: u64 = 0x1_0000;
    pub const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
}

/// Process creation, signal, and `wait4` constants.
pub mod proc {
    pub const CLONE_VM: u64 = 0x0000_0100;
    pub const CLONE_FS: u64 = 0x0000_0200;
    pub const CLONE_VFORK: u64 = 0x0000_4000;
    pub const CLONE_THREAD: u64 = 0x0001_0000;
    pub const CLONE_SETTLS: u64 = 0x0008_0000;
    pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
    pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
    pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
    pub const WNOHANG: u64 = 1;
    pub const WUNTRACED: u64 = 2;
    pub const WSTOPPED: u64 = 2;
    pub const WEXITED: u64 = 4;
    pub const WCONTINUED: u64 = 8;
    pub const WNOWAIT: u64 = 0x0100_0000;
    pub const SIGKILL: u32 = 9;
    pub const SIGTERM: u32 = 15;
    pub const SIGCHLD: u32 = 17;
    pub const SIGCONT: u32 = 18;
    pub const SIGSTOP: u32 = 19;
    pub const SIGXCPU: u32 = 24;
    pub const SIGXFSZ: u32 = 25;
}

/// POSIX `clock_gettime` / `clock_settime` clock IDs (`AArch64` Linux).
pub mod clock_id {
    pub const CLOCK_REALTIME: u64 = 0;
    pub const CLOCK_MONOTONIC: u64 = 1;
    pub const CLOCK_PROCESS_CPUTIME_ID: u64 = 2;
    pub const CLOCK_THREAD_CPUTIME_ID: u64 = 3;
    pub const CLOCK_MONOTONIC_RAW: u64 = 4;
    pub const CLOCK_REALTIME_COARSE: u64 = 5;
    pub const CLOCK_MONOTONIC_COARSE: u64 = 6;
    pub const CLOCK_BOOTTIME: u64 = 7;
}

/// `getrusage` `who` values (`AArch64` Linux).
pub mod rusage {
    pub const RUSAGE_SELF: i32 = 0;
    pub const RUSAGE_CHILDREN: i32 = -1;
    pub const RUSAGE_THREAD: i32 = 1;
}

/// `getpriority` / `setpriority` `which` values and POSIX nice bounds.
pub mod prio {
    pub const PRIO_PROCESS: u64 = 0;
    pub const PRIO_PGRP: u64 = 1;
    pub const PRIO_USER: u64 = 2;
    pub const NICE_MIN: i32 = -20;
    pub const NICE_MAX: i32 = 19;
}

/// Linux scheduling policies (`sched_setscheduler` / `sched_getscheduler`).
pub mod sched_policy {
    pub const SCHED_OTHER: u32 = 0;
    pub const SCHED_FIFO: u32 = 1;
    pub const SCHED_RR: u32 = 2;
    pub const SCHED_BATCH: u32 = 3;
    pub const SCHED_IDLE: u32 = 5;
    pub const SCHED_RESET_ON_FORK: u32 = 0x4000_0000;
}

/// `prlimit64` / `getrlimit` / `setrlimit` resource IDs (`AArch64` Linux).
pub mod rlimit {
    pub const RLIMIT_CPU: usize = 0;
    pub const RLIMIT_FSIZE: usize = 1;
    pub const RLIMIT_DATA: usize = 2;
    pub const RLIMIT_STACK: usize = 3;
    pub const RLIMIT_CORE: usize = 4;
    pub const RLIMIT_RSS: usize = 5;
    pub const RLIMIT_NPROC: usize = 6;
    pub const RLIMIT_NOFILE: usize = 7;
    pub const RLIMIT_MEMLOCK: usize = 8;
    pub const RLIMIT_AS: usize = 9;
    pub const RLIMIT_LOCKS: usize = 10;
    pub const RLIMIT_SIGPENDING: usize = 11;
    pub const RLIMIT_MSGQUEUE: usize = 12;
    pub const RLIMIT_NICE: usize = 13;
    pub const RLIMIT_RTPRIO: usize = 14;
    pub const RLIMIT_RTTIME: usize = 15;
    pub const RLIM_NLIMITS: usize = 16;
    pub const RLIM_INFINITY: u64 = u64::MAX;
}

/// `poll` event mask bits.
pub mod poll {
    pub const POLLIN: i16 = 0x0001;
    pub const POLLPRI: i16 = 0x0002;
    pub const POLLOUT: i16 = 0x0004;
    pub const POLLERR: i16 = 0x0008;
    pub const POLLHUP: i16 = 0x0010;
    pub const POLLNVAL: i16 = 0x0020;
    pub const POLLRDHUP: i16 = 0x2000;
}

/// `epoll` control operations and event flags (`AArch64` Linux).
pub mod epoll {
    pub const EPOLL_CTL_ADD: u64 = 1;
    pub const EPOLL_CTL_DEL: u64 = 2;
    pub const EPOLL_CTL_MOD: u64 = 3;
    pub const EPOLL_CLOEXEC: u64 = 0o200_0000;
    pub const EPOLLIN: u32 = 0x0000_0001;
    pub const EPOLLPRI: u32 = 0x0000_0002;
    pub const EPOLLOUT: u32 = 0x0000_0004;
    pub const EPOLLERR: u32 = 0x0000_0008;
    pub const EPOLLHUP: u32 = 0x0000_0010;
    pub const EPOLLRDHUP: u32 = 0x0000_2000;
    pub const EPOLLONESHOT: u32 = 1 << 30;
    pub const EPOLLET: u32 = 1 << 31;
}

/// `eventfd2` creation flags.
pub mod eventfd {
    pub const EFD_SEMAPHORE: u64 = 1;
    pub const EFD_NONBLOCK: u64 = 0o4000;
    pub const EFD_CLOEXEC: u64 = 0o200_0000;
}

/// Signal action flags and `sigprocmask` operations.
pub mod signal {
    pub const SIG_BLOCK: u64 = 0;
    pub const SIG_UNBLOCK: u64 = 1;
    pub const SIG_SETMASK: u64 = 2;
    pub const SA_NOCLDSTOP: u64 = 1;
    pub const SA_SIGINFO: u64 = 4;
    pub const SA_RESTORER: u64 = 0x0400_0000;
    pub const SA_ONSTACK: u64 = 0x0800_0000;
    /// Stored by `rt_sigaction`; syscall restart is not implemented (#98).
    pub const SA_RESTART: u64 = 0x1000_0000;
    pub const SA_NODEFER: u64 = 0x4000_0000;
    pub const SA_RESETHAND: u64 = 0x8000_0000;
    pub const SIGHUP: u32 = 1;
    pub const SIGINT: u32 = 2;
    pub const SIGILL: u32 = 4;
    pub const SIGTRAP: u32 = 5;
    pub const SIGBUS: u32 = 7;
    pub const SIGFPE: u32 = 8;
    pub const SIGSEGV: u32 = 11;
    pub const SIGPIPE: u32 = 13;
    pub const SIGALRM: u32 = 14;
    pub const SIGCHLD: u32 = 17;
    pub const SIGCONT: u32 = 18;
    pub const SIGSTOP: u32 = 19;
    pub const SIGTSTP: u32 = 20;
    pub const SIGTTIN: u32 = 21;
    pub const SIGTTOU: u32 = 22;
    pub const SIGURG: u32 = 23;
    pub const SIGVTALRM: u32 = 26;
    pub const SIGPROF: u32 = 27;
    pub const SIGWINCH: u32 = 28;
    pub const SIGRTMIN: u32 = 32;
    pub const SIGRTMAX: u32 = 64;
    pub const SI_USER: i32 = 0;
    pub const SI_QUEUE: i32 = -1;
    pub const SI_TKILL: i32 = -6;
    pub const CLD_EXITED: i32 = 1;
    pub const CLD_KILLED: i32 = 2;
    pub const CLD_STOPPED: i32 = 5;
    pub const CLD_CONTINUED: i32 = 6;
    /// `siginfo_t` code of a `SIGBUS` for an address that does not exist.
    pub const BUS_ADRERR: i32 = 2;
    /// `stack_t.ss_flags`: no alternate signal stack.
    pub const SS_DISABLE: i32 = 2;
}

/// Linux `AArch64` `siginfo_t` (128 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SigInfo {
    pub si_signo: i32,
    pub si_errno: i32,
    pub si_code: i32,
    pub pad0: i32,
    pub si_pid: i32,
    pub si_uid: u32,
    pub si_value: u64,
    pub pad: [u8; 96],
}

impl Default for SigInfo {
    fn default() -> Self {
        Self {
            si_signo: 0,
            si_errno: 0,
            si_code: 0,
            pad0: 0,
            si_pid: 0,
            si_uid: 0,
            si_value: 0,
            pad: [0; 96],
        }
    }
}

impl SigInfo {
    /// Construct a `SigInfo` with sender PID/UID and `sigval_t`.
    #[must_use]
    pub const fn new(si_signo: i32, si_code: i32, pid: i32, owner_uid: u32, si_value: u64) -> Self {
        Self {
            si_signo,
            si_errno: 0,
            si_code,
            pad0: 0,
            si_pid: pid,
            si_uid: owner_uid,
            si_value,
            pad: [0; 96],
        }
    }

    /// Construct a `SIGCHLD` `SigInfo` with child PID, UID, `CLD_*` code, and exit/signal status.
    #[must_use]
    pub fn child(si_code: i32, child_pid: i32, owner_uid: u32, si_status: i32) -> Self {
        Self::new(
            signal::SIGCHLD.cast_signed(),
            si_code,
            child_pid,
            owner_uid,
            u64::from(si_status.cast_unsigned()),
        )
    }

    /// Encode as a 128-byte little-endian array matching `siginfo_t`.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 128] {
        let mut out = [0u8; 128];
        out[0..4].copy_from_slice(&self.si_signo.to_le_bytes());
        out[4..8].copy_from_slice(&self.si_errno.to_le_bytes());
        out[8..12].copy_from_slice(&self.si_code.to_le_bytes());
        out[12..16].copy_from_slice(&self.pad0.to_le_bytes());
        out[16..20].copy_from_slice(&self.si_pid.to_le_bytes());
        out[20..24].copy_from_slice(&self.si_uid.to_le_bytes());
        out[24..32].copy_from_slice(&self.si_value.to_le_bytes());
        out[32..128].copy_from_slice(&self.pad);
        out
    }
}

/// `getitimer` / `setitimer` timer indices.
pub mod itimer {
    pub const ITIMER_REAL: usize = 0;
    pub const ITIMER_VIRTUAL: usize = 1;
    pub const ITIMER_PROF: usize = 2;
}

/// POSIX timer `sigevent` notification modes and `timer_settime` flags.
pub mod sigev {
    pub const SIGEV_SIGNAL: i32 = 0;
    pub const SIGEV_NONE: i32 = 1;
    pub const SIGEV_THREAD_ID: i32 = 4;
    pub const TIMER_ABSTIME: u64 = 1;
}

/// Linux `AArch64` `struct epoll_event` (16 bytes; naturally aligned, unlike `x86_64`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct EpollEvent {
    pub events: u32,
    pub pad: u32,
    pub data: u64,
}

/// Linux `AArch64` kernel `struct sigaction` passed to `rt_sigaction` (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KernelSigAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

/// Linux `AArch64` `struct winsize` for `TIOCGWINSZ` / `TIOCSWINSZ` (8 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WinSize {
    pub ws_row: u16,
    pub ws_col: u16,
    pub ws_xpixel: u16,
    pub ws_ypixel: u16,
}

/// Linux `AArch64` kernel `struct termios` for `TCGETS` / `TCSETS*` (`NCCS = 19`, 36 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Termios {
    pub c_iflag: u32,
    pub c_oflag: u32,
    pub c_cflag: u32,
    pub c_lflag: u32,
    pub c_line: u8,
    pub c_cc: [u8; 19],
}

impl Default for Termios {
    fn default() -> Self {
        let mut cc = [0u8; 19];
        cc[0] = 3; // VINTR = ^C
        cc[1] = 28; // VQUIT = ^\
        cc[2] = 127; // VERASE = DEL
        cc[3] = 21; // VKILL = ^U
        cc[4] = 4; // VEOF = ^D
        cc[6] = 1; // VMIN = 1
        Self {
            c_iflag: 0x0500, // ICRNL | IXON
            c_oflag: 0x0005, // OPOST | ONLCR
            c_cflag: 0x00bf, // B38400 | CS8 | CREAD
            c_lflag: 0x8a3b, // ISIG | ICANON | ECHO | ECHOE | ECHOK | IEXTEN
            c_line: 0,
            c_cc: cc,
        }
    }
}

/// Linux `struct new_utsname` for `uname` (390 bytes = 6 × 65-byte NUL-terminated fields).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UtsName {
    pub sysname: [u8; 65],
    pub nodename: [u8; 65],
    pub release: [u8; 65],
    pub version: [u8; 65],
    pub machine: [u8; 65],
    pub domainname: [u8; 65],
}

impl Default for UtsName {
    fn default() -> Self {
        Self {
            sysname: [0; 65],
            nodename: [0; 65],
            release: [0; 65],
            version: [0; 65],
            machine: [0; 65],
            domainname: [0; 65],
        }
    }
}

impl UtsName {
    /// System name reported by every HATOS kernel.
    pub const SYSNAME: &'static str = "HATOS";
    /// Node name reported until userspace sets one.
    pub const NODENAME: &'static str = "hatos";
    /// Kernel release reported by every HATOS kernel.
    pub const RELEASE: &'static str = "0.1.0-hatos-rust";

    /// Identity of a HATOS kernel built for `machine` (for example `x86_64`).
    #[must_use]
    pub fn hatos(version: &str, machine: &str) -> Self {
        let mut uts = Self::default();
        Self::set_field(&mut uts.sysname, Self::SYSNAME);
        Self::set_field(&mut uts.nodename, Self::NODENAME);
        Self::set_field(&mut uts.release, Self::RELEASE);
        Self::set_field(&mut uts.version, version);
        Self::set_field(&mut uts.machine, machine);
        uts
    }

    /// Copy `text` into a field, cut to 64 bytes so the field stays NUL-terminated.
    pub fn set_field(field: &mut [u8; 65], text: &str) {
        let bytes = text.as_bytes();
        let length = bytes.len().min(64);
        field.fill(0);
        field[..length].copy_from_slice(&bytes[..length]);
    }

    /// The structure as the bytes `uname` copies to userspace.
    #[must_use]
    pub fn as_bytes(&self) -> [u8; 390] {
        let mut bytes = [0; 390];
        let fields = [
            &self.sysname,
            &self.nodename,
            &self.release,
            &self.version,
            &self.machine,
            &self.domainname,
        ];
        for (index, field) in fields.into_iter().enumerate() {
            bytes[index * 65..(index + 1) * 65].copy_from_slice(field);
        }
        bytes
    }
}

/// `struct iovec` for `readv` / `writev`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct IoVec {
    pub base: u64,
    pub len: u64,
}

/// Linux `AArch64` `struct msghdr` for `sendmsg` / `recvmsg` (56 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct MsgHdr {
    pub msg_name: u64,
    pub msg_namelen: u32,
    pub pad0: u32,
    pub msg_iov: u64,
    pub msg_iovlen: u64,
    pub msg_control: u64,
    pub msg_controllen: u64,
    pub msg_flags: i32,
    pub pad1: u32,
}

/// Linux `AArch64` `struct mmsghdr` for `sendmmsg` / `recvmmsg` (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct MMsgHdr {
    pub msg_hdr: MsgHdr,
    pub msg_len: u32,
    pub pad: u32,
}

/// `fallocate(2)` mode flags.
pub mod falloc {
    pub const KEEP_SIZE: u32 = 0x01;
    pub const PUNCH_HOLE: u32 = 0x02;
}

/// Validate `fallocate(mode, offset, len)` arguments and return the target end offset.
///
/// # Errors
/// - `-EINVAL` if `offset < 0` or `len <= 0`.
/// - `-EFBIG` if `offset + len` overflows `i64`.
/// - `-EOPNOTSUPP` if `mode != 0`.
pub fn validate_fallocate(mode: u32, offset: i64, len: i64) -> Result<u64, i64> {
    if offset < 0 || len <= 0 {
        return Err(-errno::EINVAL);
    }
    let end = offset.checked_add(len).ok_or(-errno::EFBIG)?;
    if mode != 0 {
        return Err(-errno::EOPNOTSUPP);
    }
    u64::try_from(end).map_err(|_| -errno::EINVAL)
}

/// Validate the split `pos_l` / `pos_h` offset passed to `preadv` / `pwritev` on 64-bit `AArch64`.
///
/// # Errors
/// Returns `-EINVAL` when the signed offset is negative.
pub const fn validate_preadv_offset(pos_l: u64, _pos_h: u64) -> Result<u64, i64> {
    if pos_l.cast_signed() < 0 {
        return Err(-errno::EINVAL);
    }
    Ok(pos_l)
}

/// Linux `AArch64` `struct cmsghdr` for ancillary control messages such as `SCM_RIGHTS` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CMsgHdr {
    pub cmsg_len: u64,
    pub cmsg_level: i32,
    pub cmsg_type: i32,
}

/// Linux `struct ucred` returned by `getsockopt(SOL_SOCKET, SO_PEERCRED)` (12 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct UCred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// `struct timespec` for `clock_gettime` / `nanosleep`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// `struct rlimit64` for `prlimit64`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RLimit64 {
    pub rlim_cur: u64,
    pub rlim_max: u64,
}

/// Linux `AArch64` `struct stat` (128 bytes, matching `musl/b64/aarch64`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_mode: u32,
    pub st_nlink: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub st_rdev: u64,
    pub pad0: u64,
    pub st_size: i64,
    pub st_blksize: i32,
    pub pad1: i32,
    pub st_blocks: i64,
    pub st_atime: i64,
    pub st_atime_nsec: i64,
    pub st_mtime: i64,
    pub st_mtime_nsec: i64,
    pub st_ctime: i64,
    pub st_ctime_nsec: i64,
    pub unused: [u32; 2],
}

/// Linux `struct statfs` for `AArch64` and x86-64 (120 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StatFs {
    pub f_type: u64,
    pub f_bsize: u64,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [i32; 2],
    pub f_namelen: u64,
    pub f_frsize: u64,
    pub f_flags: u64,
    pub f_spare: [u64; 4],
}

/// Linux `AArch64` `struct timeval` (16 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Timeval {
    pub tv_sec: i64,
    pub tv_usec: i64,
}

/// Linux `AArch64` `struct rusage` (144 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RUsage {
    pub ru_utime: Timeval,
    pub ru_stime: Timeval,
    pub ru_maxrss: i64,
    pub ru_ixrss: i64,
    pub ru_idrss: i64,
    pub ru_isrss: i64,
    pub ru_minflt: i64,
    pub ru_majflt: i64,
    pub ru_nswap: i64,
    pub ru_inblock: i64,
    pub ru_oublock: i64,
    pub ru_msgsnd: i64,
    pub ru_msgrcv: i64,
    pub ru_nsignals: i64,
    pub ru_nvcsw: i64,
    pub ru_nivcsw: i64,
}

/// Linux `AArch64` `struct tms` (32 bytes, `CLK_TCK = 100`).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tms {
    pub tms_utime: i64,
    pub tms_stime: i64,
    pub tms_cutime: i64,
    pub tms_cstime: i64,
}

/// Linux `AArch64` `struct sched_param` (4 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedParam {
    pub sched_priority: i32,
}

/// Linux `AArch64` `struct itimerval` (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ITimerVal {
    pub it_interval: Timeval,
    pub it_value: Timeval,
}

/// Linux `AArch64` `struct itimerspec` (32 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ITimerSpec {
    pub it_interval: Timespec,
    pub it_value: Timespec,
}

/// Linux `AArch64` `struct sigevent` (64 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SigEvent {
    pub sigev_value: u64,
    pub sigev_signo: i32,
    pub sigev_notify: i32,
    pub sigev_tid: i32,
    pub pad: [u32; 11],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aarch64_musl_struct_sizes_match_linux_abi() {
        assert_eq!(core::mem::size_of::<Stat>(), 128);
        assert_eq!(core::mem::size_of::<Flock>(), 32);
        assert_eq!(core::mem::size_of::<StatFs>(), 120);
        assert_eq!(core::mem::size_of::<Timeval>(), 16);
        assert_eq!(core::mem::size_of::<RUsage>(), 144);
        assert_eq!(core::mem::size_of::<Tms>(), 32);
        assert_eq!(core::mem::size_of::<SchedParam>(), 4);
        assert_eq!(core::mem::size_of::<ITimerVal>(), 32);
        assert_eq!(core::mem::size_of::<ITimerSpec>(), 32);
        assert_eq!(core::mem::size_of::<SigEvent>(), 64);
        assert_eq!(core::mem::size_of::<IoVec>(), 16);
        assert_eq!(core::mem::size_of::<Timespec>(), 16);
        assert_eq!(core::mem::size_of::<RLimit64>(), 16);
        assert_eq!(core::mem::size_of::<EpollEvent>(), 16);
        assert_eq!(core::mem::offset_of!(EpollEvent, data), 8);
        assert_eq!(core::mem::size_of::<KernelSigAction>(), 32);
        assert_eq!(core::mem::size_of::<SigInfo>(), 128);
        assert_eq!(core::mem::offset_of!(SigInfo, si_pid), 16);
        assert_eq!(core::mem::offset_of!(SigInfo, si_uid), 20);
        assert_eq!(core::mem::offset_of!(SigInfo, si_value), 24);
        let child_si = SigInfo::child(signal::CLD_EXITED, 42, 1000, 7).to_bytes();
        assert_eq!(
            i32::from_le_bytes(child_si[0..4].try_into().unwrap()),
            signal::SIGCHLD.cast_signed()
        );
        assert_eq!(
            i32::from_le_bytes(child_si[8..12].try_into().unwrap()),
            signal::CLD_EXITED
        );
        assert_eq!(i32::from_le_bytes(child_si[16..20].try_into().unwrap()), 42);
        assert_eq!(
            u32::from_le_bytes(child_si[20..24].try_into().unwrap()),
            1000
        );
        assert_eq!(i32::from_le_bytes(child_si[24..28].try_into().unwrap()), 7);
        assert_eq!(core::mem::size_of::<WinSize>(), 8);
        assert_eq!(core::mem::size_of::<Termios>(), 36);
        assert_eq!(core::mem::size_of::<UtsName>(), 390);
        assert_eq!(core::mem::size_of::<MsgHdr>(), 56);
        assert_eq!(core::mem::size_of::<MMsgHdr>(), 64);
        assert_eq!(core::mem::offset_of!(MMsgHdr, msg_len), 56);
        assert_eq!(validate_fallocate(0, 10, 20), Ok(30));
        assert_eq!(validate_fallocate(0, -1, 10), Err(-errno::EINVAL));
        assert_eq!(validate_fallocate(0, 0, 0), Err(-errno::EINVAL));
        assert_eq!(validate_fallocate(0, i64::MAX, 1), Err(-errno::EFBIG));
        assert_eq!(
            validate_fallocate(falloc::KEEP_SIZE, 0, 10),
            Err(-errno::EOPNOTSUPP)
        );
        assert_eq!(validate_preadv_offset(128, 0), Ok(128));
        assert_eq!(
            validate_preadv_offset((-1i64).cast_unsigned(), 0),
            Err(-errno::EINVAL)
        );
        assert_eq!(core::mem::offset_of!(MsgHdr, msg_iov), 16);
        assert_eq!(core::mem::offset_of!(MsgHdr, msg_control), 32);
        assert_eq!(core::mem::size_of::<CMsgHdr>(), 16);
        assert_eq!(core::mem::size_of::<UCred>(), 12);
        assert_eq!(nr::MREMAP, 216);
        assert_eq!(mremap::MAYMOVE, 1);
        assert_eq!(mremap::FIXED, 2);
        assert_eq!(mremap::DONTUNMAP, 4);
        assert_eq!(madv::NORMAL, 0);
        assert_eq!(madv::RANDOM, 1);
        assert_eq!(madv::SEQUENTIAL, 2);
        assert_eq!(madv::WILLNEED, 3);
        assert_eq!(madv::DONTNEED, 4);
        assert_eq!(madv::FREE, 8);
    }

    #[test]
    fn uts_name_reports_the_hatos_identity() {
        let uts = UtsName::hatos("HATOS-kernel test", "x86_64");
        let bytes = uts.as_bytes();
        let field = |index: usize| {
            let field = &bytes[index * 65..(index + 1) * 65];
            let end = field.iter().position(|&byte| byte == 0).unwrap();
            core::str::from_utf8(&field[..end]).unwrap()
        };
        assert_eq!(field(0), "HATOS");
        assert_eq!(field(1), "hatos");
        assert_eq!(field(2), "0.1.0-hatos-rust");
        assert_eq!(field(3), "HATOS-kernel test");
        assert_eq!(field(4), "x86_64");
        assert_eq!(field(5), "");
    }

    #[test]
    fn uts_name_field_is_cut_and_stays_terminated() {
        let mut field = [0xff; 65];
        UtsName::set_field(&mut field, core::str::from_utf8(&[b'a'; 80]).unwrap());
        assert_eq!(field[..64], [b'a'; 64]);
        assert_eq!(field[64], 0);
        UtsName::set_field(&mut field, "b");
        assert_eq!(&field[..2], b"b\0");
        assert!(field[2..].iter().all(|&byte| byte == 0));
    }
}
