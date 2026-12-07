#ifndef __aarch64__
#error "AArch64 compiler required for Linux arm64 UAPI layout extraction"
#endif

#include <stddef.h>
#include <linux/types.h>
#include <linux/auxvec.h>
#include <linux/elf.h>
#include <linux/eventpoll.h>
#include <linux/fb.h>
#include <linux/futex.h>
#include <linux/input.h>
#include <linux/mman.h>
#include <linux/netlink.h>
#include <linux/resource.h>
#include <linux/signal.h>
#include <linux/socket.h>
#include <linux/stat.h>
#include <linux/sysinfo.h>
#include <linux/termios.h>
#include <linux/time.h>
#include <linux/time_types.h>
#include <linux/un.h>
#include <linux/utsname.h>
#include <linux/watchdog.h>
#include <linux/in.h>
#include <asm/ioctls.h>
#include <asm/socket.h>
#include <asm/stat.h>
#include <asm/statfs.h>
#include <asm/termbits.h>

#define DEFINE(sym, val) \
    asm volatile("\n-> " #sym " %0\n" : : "i" ((unsigned long long)(val)))

#define OFFSET(sym, str, mem) \
    DEFINE(sym, offsetof(str, mem))

void hatos_abi_probe(void) {
    /* Struct sizes and key field offsets */
    DEFINE(SIZEOF_STRUCT_STAT, sizeof(struct stat));
    OFFSET(OFF_STAT_ST_MODE, struct stat, st_mode);
    OFFSET(OFF_STAT_ST_SIZE, struct stat, st_size);
    DEFINE(SIZEOF_STRUCT_STATX, sizeof(struct statx));
    DEFINE(SIZEOF_STRUCT_STATFS, sizeof(struct statfs));
    DEFINE(SIZEOF_STRUCT_TIMESPEC, sizeof(struct __kernel_timespec));
    DEFINE(SIZEOF_STRUCT_SIGACTION, sizeof(struct sigaction));
    DEFINE(SIZEOF_SIGINFO_T, sizeof(siginfo_t));
    DEFINE(SIZEOF_STRUCT_EPOLL_EVENT, sizeof(struct epoll_event));
    DEFINE(SIZEOF_STRUCT_SOCKADDR_UN, sizeof(struct sockaddr_un));
    DEFINE(SIZEOF_STRUCT_SOCKADDR_IN, sizeof(struct sockaddr_in));
    DEFINE(SIZEOF_STRUCT_SOCKADDR_NL, sizeof(struct sockaddr_nl));
    DEFINE(SIZEOF_STRUCT_TERMIOS, sizeof(struct termios));
    DEFINE(SIZEOF_STRUCT_WINSIZE, sizeof(struct winsize));
    DEFINE(SIZEOF_STRUCT_FB_VAR_SCREENINFO, sizeof(struct fb_var_screeninfo));
    DEFINE(SIZEOF_STRUCT_FB_FIX_SCREENINFO, sizeof(struct fb_fix_screeninfo));
    DEFINE(SIZEOF_STRUCT_INPUT_EVENT, sizeof(struct input_event));
    DEFINE(SIZEOF_STRUCT_RLIMIT64, sizeof(struct rlimit64));
    DEFINE(SIZEOF_STRUCT_NEW_UTSNAME, sizeof(struct new_utsname));
    DEFINE(SIZEOF_STRUCT_SYSINFO, sizeof(struct sysinfo));

    /* Auxiliary vector keys */
    DEFINE(CONST_AT_NULL, AT_NULL);
    DEFINE(CONST_AT_PHDR, AT_PHDR);
    DEFINE(CONST_AT_PHENT, AT_PHENT);
    DEFINE(CONST_AT_PHNUM, AT_PHNUM);
    DEFINE(CONST_AT_PAGESZ, AT_PAGESZ);
    DEFINE(CONST_AT_BASE, AT_BASE);
    DEFINE(CONST_AT_FLAGS, AT_FLAGS);
    DEFINE(CONST_AT_ENTRY, AT_ENTRY);
    DEFINE(CONST_AT_UID, AT_UID);
    DEFINE(CONST_AT_EUID, AT_EUID);
    DEFINE(CONST_AT_GID, AT_GID);
    DEFINE(CONST_AT_EGID, AT_EGID);
    DEFINE(CONST_AT_PLATFORM, AT_PLATFORM);
    DEFINE(CONST_AT_HWCAP, AT_HWCAP);
    DEFINE(CONST_AT_CLKTCK, AT_CLKTCK);
    DEFINE(CONST_AT_SECURE, AT_SECURE);
    DEFINE(CONST_AT_RANDOM, AT_RANDOM);
    DEFINE(CONST_AT_HWCAP2, AT_HWCAP2);
    DEFINE(CONST_AT_EXECFN, AT_EXECFN);
    DEFINE(CONST_AT_SYSINFO_EHDR, AT_SYSINFO_EHDR);

    /* Representative device ioctls */
    DEFINE(CONST_TCGETS, TCGETS);
    DEFINE(CONST_TCSETS, TCSETS);
    DEFINE(CONST_TIOCGWINSZ, TIOCGWINSZ);
    DEFINE(CONST_TIOCSWINSZ, TIOCSWINSZ);
    DEFINE(CONST_FIONBIO, FIONBIO);
    DEFINE(CONST_FBIOGET_VSCREENINFO, FBIOGET_VSCREENINFO);
    DEFINE(CONST_FBIOGET_FSCREENINFO, FBIOGET_FSCREENINFO);
    DEFINE(CONST_EVIOCGVERSION, EVIOCGVERSION);
    DEFINE(CONST_WDIOC_GETSUPPORT, WDIOC_GETSUPPORT);

    /* Netlink & socket option constants */
    DEFINE(CONST_NETLINK_ROUTE, NETLINK_ROUTE);
    DEFINE(CONST_NETLINK_KOBJECT_UEVENT, NETLINK_KOBJECT_UEVENT);
    DEFINE(CONST_NETLINK_GENERIC, NETLINK_GENERIC);
    DEFINE(CONST_SOL_SOCKET, SOL_SOCKET);
    DEFINE(CONST_SO_REUSEADDR, SO_REUSEADDR);
    DEFINE(CONST_SO_PEERCRED, SO_PEERCRED);
    DEFINE(CONST_SO_RCVBUF, SO_RCVBUF);
    DEFINE(CONST_SO_SNDBUF, SO_SNDBUF);

    /* Clocks, futex, epoll, mmap */
    DEFINE(CONST_CLOCK_REALTIME, CLOCK_REALTIME);
    DEFINE(CONST_CLOCK_MONOTONIC, CLOCK_MONOTONIC);
    DEFINE(CONST_CLOCK_PROCESS_CPUTIME_ID, CLOCK_PROCESS_CPUTIME_ID);
    DEFINE(CONST_CLOCK_THREAD_CPUTIME_ID, CLOCK_THREAD_CPUTIME_ID);
    DEFINE(CONST_CLOCK_BOOTTIME, CLOCK_BOOTTIME);
    DEFINE(CONST_FUTEX_WAIT, FUTEX_WAIT);
    DEFINE(CONST_FUTEX_WAKE, FUTEX_WAKE);
    DEFINE(CONST_FUTEX_PRIVATE_FLAG, FUTEX_PRIVATE_FLAG);
    DEFINE(CONST_EPOLLIN, EPOLLIN);
    DEFINE(CONST_EPOLLOUT, EPOLLOUT);
    DEFINE(CONST_EPOLLET, EPOLLET);
    DEFINE(CONST_MAP_SHARED, MAP_SHARED);
    DEFINE(CONST_MAP_PRIVATE, MAP_PRIVATE);
    DEFINE(CONST_MAP_FIXED, MAP_FIXED);
    DEFINE(CONST_MAP_ANONYMOUS, MAP_ANONYMOUS);
    DEFINE(CONST_MAP_FIXED_NOREPLACE, MAP_FIXED_NOREPLACE);
}
