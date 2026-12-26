/* z2fork.c -- Z2 shim: process primitives + in-process sandbox for the Zygote prototype.
 *
 * Z1 needed 91 lines to fork/wait.  Z2 keeps those (raw `syscall` instructions,
 * because bionic exports fork/waitpid only under symbol versions a -nostdlib
 * .so cannot bind) and adds the pieces the in-process sandbox needs:
 *
 *   - wait4 with options + the current SIGCHLD disposition (ECHILD diagnosis),
 *   - unshare(CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWPID),
 *   - private mounts (tmpfs /data/data, tmpfs /data/zygote-private, proc),
 *   - a seccomp-BPF blocklist installed while the process still has
 *     CAP_SYS_ADMIN in its own user namespace (AOSP order), then
 *   - an explicit capability drop (there is no uid change we can make
 *     unprivileged -- only one uid is mapped in the parent user namespace),
 *     and setresuid last, as AOSP does.
 *
 * Everything is raw syscalls: no bionic headers, no libc.
 *
 * Build (same recipe as crates/acos-art/shim/artshim.c):
 *   clang -nostdlib -ffreestanding -fno-builtin -fno-stack-protector \
 *         -fPIC -shared -O2 -o libz2fork.so z2fork.c
 */
typedef int jint;
typedef long jlong;
typedef unsigned long usize;
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned char u8;

struct ts {
  long sec;
  long nsec;
};

#define EXPORT __attribute__((visibility("default")))
#define NULL ((void *)0)

/* x86_64 syscall numbers. */
#define SYS_read 0
#define SYS_write 1
#define SYS_close 3
#define SYS_stat 4
#define SYS_lstat 6
#define SYS_mkdir 83
#define SYS_getpid 39
#define SYS_getppid 110
#define SYS_getuid 102
#define SYS_getgid 104
#define SYS_geteuid 107
#define SYS_setresuid 117
#define SYS_setresgid 119
#define SYS_setgroups 116
#define SYS_capset 126
#define SYS_prctl 157
#define SYS_ptrace 101
#define SYS_mount 165
#define SYS_unshare 272
#define SYS_openat 257
#define SYS_setpgid 109
#define SYS_fork 57
#define SYS_wait4 61
#define SYS_pipe2 293
#define SYS_kill 62
#define SYS_rt_sigaction 13
#define SYS_clock_gettime 228
#define SYS_exit_group 231
#define SYS_mount_setattr 442

#define AT_FDCWD (-100)
#define O_WRONLY 1
#define O_CREAT 0100
#define O_TRUNC 01000
#define O_NOFOLLOW 0400000
#define O_CLOEXEC 02000000

#define CLONE_NEWNS 0x00020000
#define CLONE_NEWPID 0x20000000
#define CLONE_NEWUSER 0x10000000
#define MS_NOSUID 2
#define MS_NODEV 4
#define MS_NOEXEC 8
#define MS_BIND 4096
#define MS_REC 16384
#define MS_PRIVATE (1 << 18)

#define ENOENT 2
#define EEXIST 17
#define ENOTDIR 20
#define EISDIR 21
#define EINVAL 22
#define ENAMETOOLONG 36
#define ELOOP 40
#define S_IFMT 0170000
#define S_IFDIR 0040000
#define S_IFLNK 0120000

#define PR_SET_NAME 15
#define PR_SET_SECCOMP 22
#define PR_GET_SECCOMP 21
#define PR_SET_NO_NEW_PRIVS 38
#define PR_CAPBSET_DROP 24
#define SECCOMP_MODE_FILTER 2

#define SIGCHLD 17
#define SIG_DFL 0
#define WNOHANG 1
#define __WALL 0x40000000

static long z2_sys6(long n, long a, long b, long c, long d, long e, long f) {
  register long r10 __asm__("r10") = d;
  register long r8 __asm__("r8") = e;
  register long r9 __asm__("r9") = f;
  long ret;
  __asm__ volatile("syscall"
                   : "=a"(ret)
                   : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9)
                   : "rcx", "r11", "memory");
  return ret;
}
static long z2_sys5(long n, long a, long b, long c, long d, long e) {
  return z2_sys6(n, a, b, c, d, e, 0);
}
static long z2_sys4(long n, long a, long b, long c, long d) {
  return z2_sys6(n, a, b, c, d, 0, 0);
}
static long z2_sys3(long n, long a, long b, long c) { return z2_sys6(n, a, b, c, 0, 0, 0); }
static long z2_sys2(long n, long a, long b) { return z2_sys6(n, a, b, 0, 0, 0, 0); }
static long z2_sys1(long n, long a) { return z2_sys6(n, a, 0, 0, 0, 0, 0); }
static long z2_sys0(long n) { return z2_sys6(n, 0, 0, 0, 0, 0, 0); }

/* ------------------------------------------------------------------ process */

EXPORT jint Java_dev_acos_z1_Nat_fork(void) { return (jint)z2_sys0(SYS_fork); }
EXPORT jint Java_dev_acos_z1_Nat_getpid(void) { return (jint)z2_sys0(SYS_getpid); }
EXPORT jint Java_dev_acos_z1_Nat_getppid(void) { return (jint)z2_sys0(SYS_getppid); }
EXPORT jint Java_dev_acos_z1_Nat_getuid(void) { return (jint)z2_sys0(SYS_getuid); }
EXPORT jint Java_dev_acos_z1_Nat_getgid(void) { return (jint)z2_sys0(SYS_getgid); }
EXPORT jint Java_dev_acos_z1_Nat_geteuid(void) { return (jint)z2_sys0(SYS_geteuid); }

/* ZPROD1: give a zygote session its own process group so the *zygote* can end
 * exactly that session.  Called in the forked child (A) before it unshares
 * anything and before it forks B/C; B and C then inherit pgid == A's pid, so a
 * single kill(-A, SIGKILL) takes the whole session down and nothing else.
 * Returns 0 on success, -errno otherwise. */
EXPORT jint Java_dev_acos_z1_Nat_setpgid0(void) {
  return (jint)z2_sys2(SYS_setpgid, 0, 0);
}

static long wait_any(int pid, int options) {
  int st = 0;
  long r = z2_sys4(SYS_wait4, (long)pid, (long)&st, (long)options, 0);
  return r * 4294967296L + (long)(unsigned int)st;
}

/* (wait4 return << 32) | status.  ret < 0 is -errno (raw syscall convention). */
EXPORT jlong Java_dev_acos_z1_Nat_waitPid(void *env, void *cls, jint pid) { return (jlong)wait_any(pid, 0); }
EXPORT jlong Java_dev_acos_z1_Nat_waitPidOpt(void *env, void *cls, jint pid, jint options) {
  return (jlong)wait_any(pid, options);
}

/* Overflow-safe enough for 10 threads: return the status word only. */
EXPORT jint Java_dev_acos_z1_Nat_waitStatus(void *env, void *cls, jint pid, jint options) {
  int st = 0;
  z2_sys4(SYS_wait4, (long)pid, (long)&st, (long)options, 0);
  return (jint)st;
}

struct ksigaction {
  void *handler;
  unsigned long flags;
  void *restorer;
  unsigned long mask;
};

static long sigaction_set(int sig, void *handler) {
  struct ksigaction sa;
  sa.handler = handler;
  sa.flags = 0;
  sa.restorer = 0;
  sa.mask = 0;
  return z2_sys4(SYS_rt_sigaction, (long)sig, (long)&sa, 0, 8);
}

EXPORT jint Java_dev_acos_z1_Nat_resetSigchld(void) {
  return (jint)sigaction_set(SIGCHLD, (void *)SIG_DFL);
}

/* (handler << 32) | flags; handler 0 = SIG_DFL, 1 = SIG_IGN. */
EXPORT jlong Java_dev_acos_z1_Nat_sigchldAction(void) {
  struct ksigaction old;
  old.handler = 0;
  old.flags = 0;
  old.restorer = 0;
  old.mask = 0;
  long r = z2_sys4(SYS_rt_sigaction, (long)SIGCHLD, 0, (long)&old, 8);
  if (r < 0) return (jlong)r;
  return (jlong)(unsigned long)old.handler * 4294967296L + (jlong)old.flags;
}

EXPORT jlong Java_dev_acos_z1_Nat_nanos(void) {
  struct ts t;
  t.sec = 0;
  t.nsec = 0;
  if (z2_sys2(SYS_clock_gettime, 1 /* CLOCK_MONOTONIC */, (long)&t) != 0) return 0;
  return (jlong)t.sec * 1000000000L + (jlong)t.nsec;
}

EXPORT jint Java_dev_acos_z1_Nat_kill(void *env, void *cls, jint pid, jint sig) {
  return (jint)z2_sys2(SYS_kill, (long)pid, (long)sig);
}

/* ----------------------------------------------------------------- file i/o */

static long z2_write_file(const char *path, const char *s, long len) {
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)path, O_WRONLY | O_CLOEXEC, 0);
  if (fd < 0) return fd;
  long r = z2_sys3(SYS_write, fd, (long)s, len);
  z2_sys1(SYS_close, fd);
  return r == len ? 0 : (r < 0 ? r : -5);
}

static int z2_strlen(const char *s) {
  int n = 0;
  while (s[n]) n++;
  return n;
}

/* -------------------------------------------------- Z4 per-session sandbox */

static char *z2_append(char *p, const char *s);

/* Z4/X1Z: read `/sessions/<tag>/binds` (one `src<TAB>dst[<TAB>ro|rw]` per line,
 * written by the host from the launcher's session contract) and bind-mount every
 * pair in the child's private mount namespace. Raw syscalls only; a bind from a
 * mount owned by the parent user namespace is allowed and produces a locked
 * mount (measured: `unshare -Urm` inside bwrap --cap-drop ALL, Z4 §2). */
static int z2_streq(const char *a, const char *b) {
  while (*a && *b && *a == *b) {
    a++;
    b++;
  }
  return *a == *b;
}

static int z2_starts_with(const char *s, const char *p) {
  while (*p) {
    if (*s != *p) return 0;
    s++;
    p++;
  }
  return 1;
}

static long z2_path_mode(const char *path, int follow, unsigned int *mode) {
  static unsigned char st[144] __attribute__((aligned(8)));
  long r = z2_sys2(follow ? SYS_stat : SYS_lstat, (long)path, (long)st);
  if (r < 0) return r;
  *mode = *(unsigned int *)(void *)(st + 24);
  return 0;
}

/* Reject relative paths, empty/dot/dotdot components, trailing slashes, and
 * paths that do not fit the caller's static buffers. */
static long z2_valid_path(const char *p) {
  if (!p || p[0] != '/') return -EINVAL;
  int len = z2_strlen(p);
  if (len <= 1 || len >= 512 || p[len - 1] == '/') return -EINVAL;
  const char *s = p + 1;
  for (;;) {
    const char *seg = s;
    while (*s && *s != '/') s++;
    int n = (int)(s - seg);
    if (n == 0) return -EINVAL;
    if (n == 1 && seg[0] == '.') return -EINVAL;
    if (n == 2 && seg[0] == '.' && seg[1] == '.') return -EINVAL;
    if (!*s) break;
    s++;
  }
  return 0;
}

/* Only the keeper's two host-visible roots may be bind sources. */
static long z2_valid_src(const char *src) {
  long r = z2_valid_path(src);
  if (r < 0) return r;
  if (!z2_starts_with(src, "/sessions/") &&
      !z2_starts_with(src, "/session-data/"))
    return -EINVAL;
  return 0;
}

static long z2_mkdir_one(const char *path) {
  unsigned int mode = 0;
  long r = z2_path_mode(path, 0, &mode);
  if (r == 0) return (mode & S_IFMT) == S_IFDIR ? 0 : -ENOTDIR;
  if (r != -ENOENT) return r;
  r = z2_sys2(SYS_mkdir, (long)path, 0700);
  if (r == 0) return 0;
  if (r == -EEXIST) {
    r = z2_path_mode(path, 0, &mode);
    if (r < 0) return r;
    return (mode & S_IFMT) == S_IFDIR ? 0 : -ENOTDIR;
  }
  return r;
}

static long z2_mkdir_p(const char *path) {
  char tmp[512];
  int len = z2_strlen(path);
  if (len <= 0 || len >= (int)sizeof(tmp)) return -ENAMETOOLONG;
  for (int i = 0; i <= len; i++) tmp[i] = path[i];
  for (int i = 1; i < len; i++) {
    if (tmp[i] == '/') {
      tmp[i] = 0;
      long r = z2_mkdir_one(tmp);
      tmp[i] = '/';
      if (r < 0) return r;
    }
  }
  return z2_mkdir_one(tmp);
}

static long z2_parent_of(const char *path, char *out, int cap) {
  int len = z2_strlen(path);
  int slash = -1;
  for (int i = len - 1; i >= 0; i--) {
    if (path[i] == '/') {
      slash = i;
      break;
    }
  }
  if (slash <= 0) return -EINVAL;
  int n = slash;
  if (n >= cap) return -ENAMETOOLONG;
  for (int i = 0; i < n; i++) out[i] = path[i];
  out[n] = 0;
  return 0;
}

static long z2_ensure_dst(const char *dst, int want_dir) {
  char parent[512];
  long r = z2_parent_of(dst, parent, (int)sizeof(parent));
  if (r < 0) return r;
  if (z2_strlen(parent) > 1) {
    r = z2_mkdir_p(parent);
    if (r < 0) return r;
  }
  unsigned int mode = 0;
  r = z2_path_mode(dst, 0, &mode);
  if (r == 0) {
    if (want_dir) return (mode & S_IFMT) == S_IFDIR ? 0 : -ENOTDIR;
    if ((mode & S_IFMT) == S_IFDIR) return -EISDIR;
    if ((mode & S_IFMT) == S_IFLNK) return -ELOOP;
    return 0;
  }
  if (r != -ENOENT) return r;
  if (want_dir) {
    r = z2_sys2(SYS_mkdir, (long)dst, 0700);
    return r == -EEXIST ? z2_ensure_dst(dst, 1) : r;
  }
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)dst,
                    O_WRONLY | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
  if (fd < 0) return fd;
  z2_sys1(SYS_close, fd);
  return 0;
}

static long z4_bind_one(const char *src, const char *dst, int ro) {
  unsigned int mode = 0;
  long r = z2_path_mode(src, 1, &mode);
  if (r < 0) return r;
  int is_dir = (mode & S_IFMT) == S_IFDIR;
  r = z2_ensure_dst(dst, is_dir);
  if (r < 0) return r;
  long flags = MS_BIND | (is_dir ? MS_REC : 0);
  r = z2_sys5(SYS_mount, (long)src, (long)dst, 0, flags, 0);
  if (r < 0) return r;
  if (ro) {
    /* X1Z: MS_BIND|MS_REMOUNT to read-only returns EPERM for a bind from the
     * parent user namespace's locked mount; mount_setattr sets the attribute on
     * the mount this child namespace owns. Failure is fail-closed. */
    unsigned long attr[4];
    attr[0] = 1 /* MOUNT_ATTR_RDONLY */;
    attr[1] = 0;
    attr[2] = 0;
    attr[3] = 0;
    r = z2_sys5(SYS_mount_setattr, AT_FDCWD, (long)dst, 0, (long)attr, 32);
    if (r < 0) return r;
  }
  return 0;
}

static char *z4_append_int(char *p, int v) {
  char tmp[16];
  int n = 0;
  do {
    tmp[n++] = (char)('0' + (v % 10));
    v /= 10;
  } while (v);
  while (n) *p++ = tmp[--n];
  return p;
}

static long z4_read_binds(int tag, char *buf, int cap) {
  char path[64];
  char *p = z2_append(path, "/sessions/");
  p = z4_append_int(p, tag);
  p = z2_append(p, "/binds");
  *p = 0;
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)path, 0 /* O_RDONLY */, 0);
  if (fd < 0) return fd;
  long n = z2_sys3(SYS_read, fd, (long)buf, cap - 1);
  z2_sys1(SYS_close, fd);
  if (n < 0) return n;
  if (n >= cap - 1) return -ENAMETOOLONG;
  buf[n] = 0;
  return n;
}

/* X1Z: read `/sessions/<tag>/intent.hex` (the session launcher's built launch
 * Intent bytes, published by `Sandbox::command`) into `buf`. Returns the byte
 * count, 0 if omitted, or -errno. The caller validates the hex. */
static long z4_read_intent(int tag, char *buf, long cap) {
  char path[64];
  char *p = z2_append(path, "/sessions/");
  p = z4_append_int(p, tag);
  p = z2_append(p, "/intent.hex");
  *p = 0;
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)path, O_CLOEXEC | O_NOFOLLOW, 0);
  if (fd < 0) return fd == -ENOENT ? 0 : fd;
  long total = 0;
  for (;;) {
    if (total >= cap) {
      z2_sys1(SYS_close, fd);
      return -ENAMETOOLONG;
    }
    long n = z2_sys3(SYS_read, fd, (long)(buf + total), cap - total - 1);
    if (n < 0) {
      z2_sys1(SYS_close, fd);
      return n;
    }
    if (n == 0) break;
    total += n;
  }
  z2_sys1(SYS_close, fd);
  buf[total] = 0;
  return total;
}

static int z4_is_hex(char c) {
  return (c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F');
}

/* X1Z: the classloader-loaded shim has no libc dependency, so it cannot bind
 * `setenv` at load time. Resolve the symbol from the mapped libc ELF with raw
 * syscalls and unaligned reads, then call it directly. */
static u64 z4_u64(const u8 *p) {
  u64 v = 0;
  for (int i = 7; i >= 0; i--) v = (v << 8) | p[i];
  return v;
}
static u32 z4_u32(const u8 *p) {
  return (u32)p[0] | ((u32)p[1] << 8) | ((u32)p[2] << 16) | ((u32)p[3] << 24);
}
static u16 z4_u16(const u8 *p) {
  return (u16)((u16)p[0] | ((u16)p[1] << 8));
}
static int z4_hexval(char c) {
  if (c >= '0' && c <= '9') return c - '0';
  if (c >= 'a' && c <= 'f') return c - 'a' + 10;
  if (c >= 'A' && c <= 'F') return c - 'A' + 10;
  return -1;
}

/* Return the load address of the first `offset 0` mapping whose path ends in
 * `libc.so`, parsed from `/proc/self/maps`. */
static long z4_libc_base(u64 *base_out) {
  static char maps[1 << 20];
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)"/proc/self/maps",
                    O_CLOEXEC | O_NOFOLLOW, 0);
  if (fd < 0) return fd;
  long total = 0;
  for (;;) {
    if (total >= (long)sizeof(maps) - 1) {
      z2_sys1(SYS_close, fd);
      return -ENAMETOOLONG;
    }
    long n = z2_sys3(SYS_read, fd, (long)(maps + total),
                     (long)sizeof(maps) - total - 1);
    if (n < 0) {
      z2_sys1(SYS_close, fd);
      return n;
    }
    if (n == 0) break;
    total += n;
  }
  z2_sys1(SYS_close, fd);
  maps[total] = 0;
  char *line = maps;
  while (*line) {
    char *end = line;
    while (*end && *end != '\n') end++;
    char saved = *end;
    *end = 0;
    const char *p = line;
    u64 start = 0;
    int digits = 0;
    for (;;) {
      int d = z4_hexval(*p);
      if (d < 0) break;
      start = (start << 4) | (u64)d;
      digits++;
      p++;
    }
    if (digits && *p == '-') {
      p++;
      while (z4_hexval(*p) >= 0) p++;
      if (*p == ' ') {
        while (*p == ' ') p++;
        while (*p && *p != ' ') p++; /* perms */
        while (*p == ' ') p++;
        u64 off = 0;
        int od = 0;
        for (;;) {
          int d = z4_hexval(*p);
          if (d < 0) break;
          off = (off << 4) | (u64)d;
          od++;
          p++;
        }
        if (od && off == 0) {
          const char *path = p;
          while (*path && *path != '/') path++;
          const char *tail = 0;
          for (const char *s = path; *s; s++) {
            if (s[0] == 'l' && z2_starts_with(s, "libc.so")) tail = s;
          }
          if (tail && z2_starts_with(tail, "libc.so") &&
              (tail[7] == 0 || tail[7] == '.' ||
               (tail[7] >= '0' && tail[7] <= '9'))) {
            *base_out = start;
            *end = saved;
            return 0;
          }
        }
      }
    }
    *end = saved;
    line = end + (saved == '\n' ? 1 : 0);
  }
  return -ENOENT;
}

/* Find an exported function in the mapped libc's dynamic symbol table. */
static long z4_elf_symbol(u64 map_start, const char *name, u64 *addr_out) {
  const u8 *hdr = (const u8 *)(u64)map_start;
  if (hdr[0] != 0x7f || hdr[1] != 'E' || hdr[2] != 'L' || hdr[3] != 'F')
    return -EINVAL;
  u64 phoff = z4_u64(hdr + 32);
  u16 phentsize = z4_u16(hdr + 54);
  u16 phnum = z4_u16(hdr + 56);
  if (phentsize < 56 || phnum == 0) return -EINVAL;
  u64 load_bias = map_start;
  u64 dyn_vaddr = 0;
  for (u16 i = 0; i < phnum; i++) {
    const u8 *ph = hdr + phoff + (u64)i * phentsize;
    u32 p_type = z4_u32(ph);
    u64 p_offset = z4_u64(ph + 8);
    u64 p_vaddr = z4_u64(ph + 16);
    if (p_type == 1 /* PT_LOAD */ && p_offset == 0) load_bias = map_start - p_vaddr;
    if (p_type == 2 /* PT_DYNAMIC */) dyn_vaddr = p_vaddr;
  }
  if (!dyn_vaddr) return -EINVAL;
  u64 symtab = 0, strtab = 0, gnu_hash = 0;
  u64 syment = 24;
  for (const u8 *d = (const u8 *)(u64)(load_bias + dyn_vaddr);; d += 16) {
    u64 tag = z4_u64(d);
    u64 val = z4_u64(d + 8);
    if (tag == 0) break;
    u64 ptr = val < load_bias ? load_bias + val : val;
    if (tag == 6 /* DT_SYMTAB */) symtab = ptr;
    else if (tag == 5 /* DT_STRTAB */) strtab = ptr;
    else if (tag == 0x6ffffef5 /* DT_GNU_HASH */) gnu_hash = ptr;
    else if (tag == 11 /* DT_SYMENT */) syment = val;
  }
  if (!symtab || !strtab || !gnu_hash || syment < 24) return -EINVAL;
  const u8 *gh = (const u8 *)(u64)gnu_hash;
  u32 nbuckets = z4_u32(gh);
  u32 symoffset = z4_u32(gh + 4);
  u32 bloom_size = z4_u32(gh + 8);
  if (nbuckets == 0 || bloom_size == 0) return -EINVAL;
  u64 buckets_addr = gnu_hash + 16 + 8 * (u64)bloom_size;
  u64 chains_addr = buckets_addr + 4 * (u64)nbuckets;
  u32 maxidx = 0;
  for (u32 i = 0; i < nbuckets; i++) {
    u32 b = z4_u32((const u8 *)(u64)(buckets_addr + 4 * (u64)i));
    if (b > maxidx) maxidx = b;
  }
  if (maxidx >= symoffset) {
    for (;;) {
      u32 chain = z4_u32((const u8 *)(u64)(
          chains_addr + 4 * (u64)(maxidx - symoffset)));
      if (chain & 1) break;
      maxidx++;
      if (maxidx > (1u << 22)) return -EINVAL;
    }
  }
  const u8 *sym = (const u8 *)(u64)symtab;
  const char *strs = (const char *)(u64)strtab;
  for (u32 i = 0; i <= maxidx; i++) {
    const u8 *s = sym + (u64)i * syment;
    u32 st_name = z4_u32(s);
    u16 st_shndx = z4_u16(s + 6);
    u64 st_value = z4_u64(s + 8);
    if (!st_name || !st_shndx || !st_value) continue;
    if (z2_streq(strs + st_name, name)) {
      *addr_out = load_bias + st_value;
      return 0;
    }
  }
  return -ENOENT;
}

/* K4: read `/sessions/<tag>/keystore.env` (exactly `on`, `off`, or `auto`).
 * Missing file means omitted-default `auto`; malformed content fails closed. */
static long z4_apply_keystore(int tag) {
  char path[64];
  char buf[16];
  char *p = z2_append(path, "/sessions/");
  p = z4_append_int(p, tag);
  p = z2_append(p, "/keystore.env");
  *p = 0;
  long fd = z2_sys4(SYS_openat, AT_FDCWD, (long)path, O_CLOEXEC | O_NOFOLLOW, 0);
  long mode_len = 0;
  const char *mode = "auto";
  if (fd >= 0) {
    long n = z2_sys3(SYS_read, fd, (long)buf, (long)sizeof(buf) - 1);
    z2_sys1(SYS_close, fd);
    if (n < 0) return n;
    if (n >= (long)sizeof(buf) - 1) return -EINVAL;
    if (n > 0 && buf[n - 1] == '\n') n--;
    if (n == 2 && buf[0] == 'o' && buf[1] == 'n') mode = "on";
    else if (n == 3 && buf[0] == 'o' && buf[1] == 'f' && buf[2] == 'f') mode = "off";
    else if (n == 4 && buf[0] == 'a' && buf[1] == 'u' && buf[2] == 't'
             && buf[3] == 'o') mode = "auto";
    else return -EINVAL;
    mode_len = n;
  } else if (fd != -ENOENT) {
    return fd;
  }
  (void)mode_len;
  u64 libc_base = 0;
  long r = z4_libc_base(&libc_base);
  if (r < 0) return r;
  u64 setenv_addr = 0;
  r = z4_elf_symbol(libc_base, "setenv", &setenv_addr);
  if (r < 0) return r;
  typedef int (*z4_setenv_fn)(const char *, const char *, int);
  z4_setenv_fn fn = (z4_setenv_fn)(u64)setenv_addr;
  if (fn("ACOS_ART_KEYSTORE", mode, 1) != 0) return -EINVAL;
  return 0;
}

/* X1Z: export the session's launch Intent bytes in the child process before
 * the app runs. `LaunchMain.hostLaunchIntent()` reads this environment variable
 * at call time. Missing file means no Intent. Malformed content fails closed. */
static long z4_apply_intent(int tag) {
  static char buf[65537];
  long n = z4_read_intent(tag, buf, (long)sizeof(buf));
  if (n < 0) return n;
  if (n == 0) return 0;
  if ((n & 1) || n > 65536) return -EINVAL;
  for (long i = 0; i < n; i++) {
    if (!z4_is_hex(buf[i])) return -EINVAL;
  }
  u64 libc_base = 0;
  long r = z4_libc_base(&libc_base);
  if (r < 0) return r;
  u64 setenv_addr = 0;
  r = z4_elf_symbol(libc_base, "setenv", &setenv_addr);
  if (r < 0) return r;
  typedef int (*z4_setenv_fn)(const char *, const char *, int);
  z4_setenv_fn fn = (z4_setenv_fn)(u64)setenv_addr;
  if (fn("ACOSLAUNCH_INTENT_BYTES", buf, 1) != 0) return -EINVAL;
  return 0;
}

static long z4_apply_binds(int tag, int *applied) {
  static char buf[16384];
  static char src[512];
  static char dst[512];
  long n = -1;
  /* The zygote may fork as soon as `argv` exists; the host writes `binds`
   * right after. Wait for it (30 s), then fail closed. */
  for (int i = 0; i < 3000; i++) {
    n = z4_read_binds(tag, buf, (int)sizeof(buf));
    if (n > 0) break;
    struct ts ts;
    ts.sec = 0;
    ts.nsec = 10000000L;
    z2_sys2(35 /* SYS_nanosleep */, (long)&ts, 0);
  }
  if (n <= 0) return n < 0 ? n : -1;
  *applied = 0;
  long pos = 0;
  while (pos < n) {
    long start = pos;
    while (pos < n && buf[pos] != '\n') pos++;
    long len = pos - start;
    if (pos < n) pos++;
    if (len == 0) return -EINVAL;
    if (start + len >= (long)sizeof(buf)) return -ENAMETOOLONG;
    char *line = buf + start;
    line[len] = 0;

    char *tab1 = line;
    while (*tab1 && *tab1 != '\t') tab1++;
    if (!*tab1) return -EINVAL;
    *tab1 = 0;
    char *f2 = tab1 + 1;
    char *tab2 = f2;
    while (*tab2 && *tab2 != '\t') tab2++;
    int ro = 0;
    if (*tab2 == '\t') {
      *tab2 = 0;
      char *mode = tab2 + 1;
      char *tab3 = mode;
      while (*tab3 && *tab3 != '\t') tab3++;
      if (*tab3 == '\t') return -EINVAL;
      if (z2_streq(mode, "ro")) ro = 1;
      else if (z2_streq(mode, "rw")) ro = 0;
      else return -EINVAL;
    }
    if (!*line || !*f2) return -EINVAL;
    long src_len = z2_strlen(line);
    long dst_len = z2_strlen(f2);
    if (src_len >= (long)sizeof(src) || dst_len >= (long)sizeof(dst))
      return -ENAMETOOLONG;
    for (long i = 0; i <= src_len; i++) src[i] = line[i];
    for (long i = 0; i <= dst_len; i++) dst[i] = f2[i];
    long vr = z2_valid_src(src);
    if (vr < 0) return vr;
    vr = z2_valid_path(dst);
    if (vr < 0) return vr;
    long rc = z4_bind_one(src, dst, ro);
    if (rc < 0) return rc;
    (*applied)++;
  }
  return 0;
}

static char *z2_append(char *p, const char *s) {
  while (*s) *p++ = *s++;
  return p;
}

static char *z2_append_int(char *p, long v, int width) {
  char tmp[24];
  int n = 0;
  if (v < 0) {
    *p++ = '-';
    v = -v;
  }
  do {
    tmp[n++] = (char)('0' + (v % 10));
    v /= 10;
  } while (v);
  while (n < width--) tmp[n++] = '0';
  while (n) *p++ = tmp[--n];
  return p;
}

/* ------------------------------------------------------------- namespaces */

static long z2_prctl_name(const char *name) {
  return z2_sys5(SYS_prctl, PR_SET_NAME, (long)name, 0, 0, 0);
}

/* unshare(CLONE_NEWUSER) and map exactly the one uid/gid the parent user
 * namespace allows an unprivileged process to map: our own.  Returns 0 or
 * -errno; the mapping errors are folded into the return value (-1000-n). */
static long z2_setup_user_ns(int *uid_out, int *gid_out) {
  long uid = z2_sys0(SYS_getuid);
  long gid = z2_sys0(SYS_getgid);
  *uid_out = (int)uid;
  *gid_out = (int)gid;
  long r = z2_sys1(SYS_unshare, CLONE_NEWUSER);
  if (r < 0) return r;
  char buf[96];
  char *p;
  z2_write_file("/proc/self/setgroups", "deny", 4);
  p = z2_append(buf, "0 ");
  p = z2_append_int(p, uid, 0);
  p = z2_append(p, " 1\n");
  r = z2_write_file("/proc/self/uid_map", buf, p - buf);
  if (r < 0) return -1000 + r;
  p = z2_append(buf, "0 ");
  p = z2_append_int(p, gid, 0);
  p = z2_append(p, " 1\n");
  r = z2_write_file("/proc/self/gid_map", buf, p - buf);
  if (r < 0) return -1100 + r;
  return 0;
}

EXPORT jint Java_dev_acos_z1_Nat_setupUserNs(void) {
  int uid, gid;
  return (jint)z2_setup_user_ns(&uid, &gid);
}

/* Mount + PID namespace + mounts + seccomp, all in the forked child, then the
 * app process returns to Java.  Results are inherited by the app and read back
 * through Nat.sandboxRc(slot).
 *
 * Slots: 0 userns, 1 mntns, 2 pidns, 3 mount_private, 4 tmpfs_data,
 *        5 mkdir_private, 6 tmpfs_zygote, 7 proc, 8 seccomp, 9 capset,
 *        10 setresgid, 11 setresuid_other (EPERM/EINVAL proof), 12 setresuid,
 *        13 uid_before, 14 gid_before, 15 app_pid_in_ns, 16 reaper_pid.
 */
static long z2_rc[20];

EXPORT jint Java_dev_acos_z1_Nat_sandboxRc(void *env, void *cls, jint slot) {
  if (slot < 0 || slot >= 20) return 0;
  return (jint)z2_rc[slot];
}

/* --------------------------------------------------------------- seccomp */

struct sock_filter {
  u16 code;
  u8 jt;
  u8 jf;
  u32 k;
};
struct sock_fprog {
  u16 len;
  struct sock_filter *filter;
};

#define BPF_LD 0x00
#define BPF_W 0x00
#define BPF_ABS 0x20
#define BPF_JMP 0x05
#define BPF_JEQ 0x10
#define BPF_K 0x00
#define BPF_RET 0x06
#define SECCOMP_RET_KILL_PROCESS 0x80000000u
#define SECCOMP_RET_ERRNO 0x00050000u
#define SECCOMP_RET_ALLOW 0x7fff0000u
#define AUDIT_ARCH_X86_64 0xC000003Eu

static struct sock_filter z2_filter[96];
static int z2_nf;

static void z2_emit(u16 code, u8 jt, u8 jf, u32 k) {
  if (z2_nf >= 96) return;
  z2_filter[z2_nf].code = code;
  z2_filter[z2_nf].jt = jt;
  z2_filter[z2_nf].jf = jf;
  z2_filter[z2_nf].k = k;
  z2_nf++;
}

/* Blocklist, returning EPERM (SIGSYS-free, so the app sees an error instead of
 * dying).  Deliberately not AOSP's allowlist: this prototype wants to prove a
 * filter is installed and enforced; a product would use AOSP's list. */
static const int z2_blocked[] = {
    101,  /* ptrace           */
    165,  /* mount            */
    166,  /* umount2          */
    155,  /* pivot_root       */
    161,  /* chroot           */
    272,  /* unshare          */
    308,  /* setns            */
    57,   /* fork             */
    58,   /* vfork            */
    321,  /* bpf              */
    250,  /* keyctl           */
    248,  /* add_key          */
    249,  /* request_key      */
    310,  /* process_vm_readv */
    311,  /* process_vm_writev*/
    246,  /* kexec_load       */
    320,  /* kexec_file_load  */
    175,  /* init_module      */
    313,  /* finit_module     */
    176,  /* delete_module    */
    304,  /* open_by_handle_at*/
    303,  /* name_to_handle_at*/
    172,  /* iopl             */
    173,  /* ioperm           */
    323,  /* userfaultfd      */
    298,  /* perf_event_open  */
    167,  /* swapon           */
    168,  /* swapoff          */
    169,  /* reboot           */
    170,  /* sethostname      */
    171,  /* setdomainname    */
    163,  /* acct             */
    164,  /* settimeofday     */
    227,  /* clock_settime    */
    159,  /* adjtimex         */
    305,  /* clock_adjtime    */
    103,  /* syslog           */
    153,  /* vhangup          */
    133,  /* mknod            */
    259,  /* mknodat          */
};

static long z2_install_seccomp(void) {
  int i;
  z2_nf = 0;
  z2_emit(BPF_LD | BPF_W | BPF_ABS, 0, 0, 4);              /* seccomp_data.arch */
  z2_emit(BPF_JMP | BPF_JEQ | BPF_K, 1, 0, AUDIT_ARCH_X86_64);
  z2_emit(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_KILL_PROCESS);
  z2_emit(BPF_LD | BPF_W | BPF_ABS, 0, 0, 0);              /* seccomp_data.nr */
  for (i = 0; i < (int)(sizeof(z2_blocked) / sizeof(z2_blocked[0])); i++) {
    z2_emit(BPF_JMP | BPF_JEQ | BPF_K, 0, 1, (u32)z2_blocked[i]);
    z2_emit(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_ERRNO | 1 /* EPERM */);
  }
  z2_emit(BPF_RET | BPF_K, 0, 0, SECCOMP_RET_ALLOW);
  struct sock_fprog prog;
  prog.len = (u16)z2_nf;
  prog.filter = z2_filter;
  z2_sys2(SYS_prctl, PR_SET_NO_NEW_PRIVS, 1);
  return z2_sys3(SYS_prctl, PR_SET_SECCOMP, SECCOMP_MODE_FILTER, (long)&prog);
}

struct cap_hdr {
  u32 version;
  int pid;
};
struct cap_data {
  u32 effective;
  u32 permitted;
  u32 inheritable;
};

/* Drop every capability, including the bounding set.  There is no uid change
 * available (see Z2.md), so this is what actually removes privilege. */
static long z2_drop_caps(void) {
  int cap;
  for (cap = 0; cap <= 40; cap++) z2_sys5(SYS_prctl, PR_CAPBSET_DROP, cap, 0, 0, 0);
  struct cap_hdr hdr;
  struct cap_data data[2];
  hdr.version = 0x20080522; /* _LINUX_CAPABILITY_VERSION_3 */
  hdr.pid = 0;
  data[0].effective = data[0].permitted = data[0].inheritable = 0;
  data[1].effective = data[1].permitted = data[1].inheritable = 0;
  return z2_sys2(SYS_capset, (long)&hdr, (long)data);
}

/* ---------------------------------------------------------- sandbox spawn */

static char *z2_pkg_path(char *buf, int tag) {
  char *p = z2_append(buf, "/data/data/pkg-");
  p = z2_append_int(p, tag, 0);
  *p = 0;
  return buf;
}

/* Called in the zygote's forked child.  Topology:
 *
 *   zygote --fork--> A (this process, starts the sandbox; stays outside the new
 *                       PID namespace and forwards the app's real wait status)
 *                     A --unshare(NEWUSER|NEWNS|NEWPID), fork--> B (PID 1)
 *                       B mounts tmpfs/proc, forks--> C (PID 2, the ART app)
 *                       B waits C and writes the raw wait status to a pipe
 *                     A reads it, re-raises a signal death, exits with the code
 *
 * Returns 0 in C only; A and B _exit().  Returns <0 only if the pipe/fork
 * failed before a child existed. */
EXPORT jint Java_dev_acos_z1_Nat_spawnSandboxed(void *env, void *cls, jint tag) {
  int uid = 0, gid = 0;
  z2_rc[13] = uid;
  z2_rc[14] = gid;
  z2_prctl_name("z2ns");

  z2_rc[0] = z2_setup_user_ns(&uid, &gid);
  z2_rc[13] = uid;
  z2_rc[14] = gid;
  if (z2_rc[0] == 0) {
    z2_rc[1] = z2_sys1(SYS_unshare, CLONE_NEWNS);
    z2_rc[2] = z2_sys1(SYS_unshare, CLONE_NEWPID);
  }

  int pfd[2] = {-1, -1};
  if (z2_sys2(SYS_pipe2, (long)pfd, O_CLOEXEC) < 0) return -30;

  long b = z2_sys0(SYS_fork);
  if (b < 0) return (jint)b;
  if (b > 0) {
    /* ---- A: status forwarder (still in the bwrap PID namespace) ---- */
    int st = 0;
    int cst = 0;
    long n;
    z2_rc[16] = b;
    z2_sys1(SYS_close, pfd[1]);
    z2_sys4(SYS_wait4, b, (long)&st, 0, 0);
    n = z2_sys3(SYS_read, pfd[0], (long)&cst, 4);
    z2_sys1(SYS_close, pfd[0]);
    if (n != 4) cst = st;
    if ((cst & 0x7f) != 0) {
      int sig = cst & 0x7f;
      sigaction_set(sig, (void *)SIG_DFL);
      z2_sys2(SYS_kill, z2_sys0(SYS_getpid), sig);
    }
    z2_sys1(SYS_exit_group, (cst >> 8) & 0xff);
    for (;;) {
    }
  }

  /* ---- B: init of the private PID namespace ---- */
  z2_sys1(SYS_close, pfd[0]);
  z2_prctl_name("z2init");
  if (z2_rc[1] == 0) {
    z2_rc[3] = z2_sys4(SYS_mount, 0, (long)"/", 0, MS_REC | MS_PRIVATE);
    z2_rc[4] = z2_sys5(SYS_mount, (long)"tmpfs", (long)"/data/data", (long)"tmpfs",
                       MS_NOSUID | MS_NODEV, (long)"mode=0700");
    char pkg[64];
    z2_pkg_path(pkg, tag);
    z2_rc[5] = z2_sys2(SYS_mkdir, (long)pkg, 0700);
    z2_rc[6] = z2_sys5(SYS_mount, (long)"tmpfs", (long)"/data/zygote-private",
                       (long)"tmpfs", MS_NOSUID | MS_NODEV, (long)"mode=0700");
    z2_rc[7] = z2_sys5(SYS_mount, (long)"proc", (long)"/proc", (long)"proc",
                       MS_NOSUID | MS_NODEV | MS_NOEXEC, 0);
  }

  long c = z2_sys0(SYS_fork);
  if (c == 0) {
    /* ---- C: the ART app ---- */
    z2_sys1(SYS_close, pfd[1]);
    z2_rc[10] = z2_sys3(SYS_setresgid, 0, 0, 0);
    z2_rc[8] = z2_install_seccomp();
    z2_rc[9] = z2_drop_caps();
    /* Proof that a non-mapped uid cannot be assumed unprivileged. */
    z2_rc[11] = z2_sys3(SYS_setresuid, 10000, 10000, 10000);
    z2_rc[12] = z2_sys3(SYS_setresuid, 0, 0, 0);
    z2_rc[15] = z2_sys0(SYS_getpid);
    z2_prctl_name("z2app");
    return 0;
  }
  if (c < 0) {
    z2_sys1(SYS_close, pfd[1]);
    return (jint)c;
  }
  /* B waits for C and hands the raw wait status back to A. */
  int st = 0;
  z2_sys4(SYS_wait4, c, (long)&st, 0, 0);
  z2_sys3(SYS_write, pfd[1], (long)&st, 4);
  z2_sys1(SYS_close, pfd[1]);
  z2_sys1(SYS_exit_group, (st >> 8) & 0xff);
  for (;;) {
  }
}

/* ----------------------------------------------------------- test probes */

/* All of these are called by Java *after* the sandbox is installed. */
/* X1Z: B could not prepare the child's mount namespace. Send an ordinary exit
 * status to A and leave: no C process may ever run without the private mounts. */
static void z4_b_fail(int *pfd, int code) {
  int st = (code & 0xff) << 8;
  z2_sys3(SYS_write, pfd[1], (long)&st, 4);
  z2_sys1(SYS_close, pfd[1]);
  z2_sys1(SYS_exit_group, code & 0xff);
  for (;;) {
  }
}

/* X1Z: hide the keeper's shared source trees after C opened its session FIFO.
 * An empty tmpfs replaces each path, so no child can read another session's
 * contract or storage even if a Landlock root would otherwise allow reads. */
static long z4_hide_source(const char *path, int allow_enoent) {
  long r = z2_sys5(SYS_mount, (long)"tmpfs", (long)path, (long)"tmpfs",
                   MS_NOSUID | MS_NODEV | MS_NOEXEC, (long)"mode=000");
  if (r < 0 && allow_enoent && r == -ENOENT) return 0;
  return r;
}

/* Called in the zygote's forked child for Z4: Z2's sandbox topology, but the
 * per-child bind mounts come from the session contract instead of a tmpfs
 * `/data/data`.  Returns 0 only in the sandboxed app process (C); the two
 * intermediate processes (`A` status forwarder, `B` PID-namespace init) exit.
 *
 * Slots: 0 userns, 1 mntns, 2 pidns, 3 mount_private, 4 binds_rc, 5 binds_n,
 *        6 proc, 7 app_pid_in_ns, 8 reaper_pid, 9 hide_sessions, 10 hide_data,
 *        13 uid_before, 14 gid_before. */
EXPORT jint Java_dev_acos_z1_Nat_spawnSession(void *env, void *cls, jint tag) {
  int uid = 0, gid = 0;
  z2_rc[13] = uid;
  z2_rc[14] = gid;
  z2_prctl_name("z4ns");

  z2_rc[0] = z2_setup_user_ns(&uid, &gid);
  z2_rc[13] = uid;
  z2_rc[14] = gid;
  if (z2_rc[0] != 0) return (jint)z2_rc[0];
  z2_rc[1] = z2_sys1(SYS_unshare, CLONE_NEWNS);
  if (z2_rc[1] != 0) return (jint)z2_rc[1];
  z2_rc[2] = z2_sys1(SYS_unshare, CLONE_NEWPID);
  if (z2_rc[2] != 0) return (jint)z2_rc[2];

  int pfd[2] = {-1, -1};
  if (z2_sys2(SYS_pipe2, (long)pfd, O_CLOEXEC) < 0) return -30;

  long b = z2_sys0(SYS_fork);
  if (b < 0) return (jint)b;
  if (b > 0) {
    /* ---- A: status forwarder (still in the zygote's PID namespace) ---- */
    int st = 0;
    int cst = 0;
    long n;
    z2_rc[8] = b;
    z2_sys1(SYS_close, pfd[1]);
    z2_sys4(SYS_wait4, b, (long)&st, 0, 0);
    n = z2_sys3(SYS_read, pfd[0], (long)&cst, 4);
    z2_sys1(SYS_close, pfd[0]);
    if (n != 4) cst = st;
    if ((cst & 0x7f) != 0) {
      int sig = cst & 0x7f;
      sigaction_set(sig, (void *)SIG_DFL);
      z2_sys2(SYS_kill, z2_sys0(SYS_getpid), sig);
    }
    z2_sys1(SYS_exit_group, (cst >> 8) & 0xff);
    for (;;) {
    }
  }

  /* ---- B: init of the private PID namespace ---- */
  z2_sys1(SYS_close, pfd[0]);
  z2_prctl_name("z4init");
  z2_rc[3] = z2_sys4(SYS_mount, 0, (long)"/", 0, MS_REC | MS_PRIVATE);
  if (z2_rc[3] != 0) z4_b_fail(pfd, 1);
  int applied = 0;
  z2_rc[4] = z4_apply_binds(tag, &applied);
  z2_rc[5] = applied;
  if (z2_rc[4] != 0) z4_b_fail(pfd, 1);
  z2_rc[6] = z2_sys5(SYS_mount, (long)"proc", (long)"/proc", (long)"proc",
                     MS_NOSUID | MS_NODEV | MS_NOEXEC, 0);
  if (z2_rc[6] != 0) z4_b_fail(pfd, 1);
  long cpuinfo = z4_bind_one("/data/cpuinfo.arm64", "/proc/cpuinfo", 1);
  if (cpuinfo < 0 && cpuinfo != -ENOENT) z4_b_fail(pfd, 1);

  long c = z2_sys0(SYS_fork);
  if (c == 0) {
    /* ---- C: the ART app process.  seccomp/Landlock are applied by the JVM
     * after this returns (the production guard .so, AOSP order). ---- */
    z2_sys1(SYS_close, pfd[1]);
    /* Z4: this session's stdout/stderr go to its own FIFO, so its launcher's
     * probe parser sees only this child's ACOSPROBE lines. */
    char fpath[64];
    char *fp = z2_append(fpath, "/sessions/");
    fp = z4_append_int(fp, tag);
    fp = z2_append(fp, "/guest.fifo");
    *fp = 0;
    long ffd = z2_sys4(SYS_openat, AT_FDCWD, (long)fpath, 1 /* O_WRONLY */, 0);
    if (ffd < 0) return (jint)ffd;
    if (z2_sys2(33 /* SYS_dup2 */, ffd, 1) < 0) return -5;
    if (z2_sys2(33 /* SYS_dup2 */, ffd, 2) < 0) return -5;
    z2_sys1(SYS_close, ffd);
    long intent_rc = z4_apply_intent(tag);
    if (intent_rc < 0) return (jint)intent_rc;
    long keystore_rc = z4_apply_keystore(tag);
    if (keystore_rc < 0) return (jint)keystore_rc;
    /* X1Z: the shared source trees are no longer needed; hide them before any
     * app code runs. `/session-data` is optional only when absent (older Z4). */
    z2_rc[9] = z4_hide_source("/sessions", 0);
    z2_rc[10] = z4_hide_source("/session-data", 1);
    if (z2_rc[9] < 0) return (jint)z2_rc[9];
    if (z2_rc[10] < 0) return (jint)z2_rc[10];
    z2_rc[7] = z2_sys0(SYS_getpid);
    z2_prctl_name("z4app");
    return 0;
  }
  if (c < 0) z4_b_fail(pfd, 1);
  int st = 0;
  z2_sys4(SYS_wait4, c, (long)&st, 0, 0);
  z2_sys3(SYS_write, pfd[1], (long)&st, 4);
  z2_sys1(SYS_close, pfd[1]);
  z2_sys1(SYS_exit_group, (st >> 8) & 0xff);
  for (;;) {
  }
}

EXPORT jint Java_dev_acos_z1_Nat_ptraceSelf(void) {
  return (jint)z2_sys4(SYS_ptrace, 0 /* PTRACE_TRACEME */, 0, 0, 0);
}

EXPORT jint Java_dev_acos_z1_Nat_mountProbe(void) {
  return (jint)z2_sys5(SYS_mount, (long)"tmpfs", (long)"/data/probe", (long)"tmpfs", 0, 0);
}

EXPORT jint Java_dev_acos_z1_Nat_unshareProbe(void) {
  return (jint)z2_sys1(SYS_unshare, CLONE_NEWNS);
}

EXPORT jint Java_dev_acos_z1_Nat_seccompStatus(void) {
  return (jint)z2_sys2(SYS_prctl, PR_GET_SECCOMP, 0);
}
