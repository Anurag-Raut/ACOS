/* artshim.c -- freestanding (no libc, no DT_NEEDED) LD_PRELOAD shim for real
 * ART running inside the Raydo bwrap mini-Android root.
 *
 *   clang -nostdlib -ffreestanding -fno-builtin -fPIC -shared -O2 \
 *         -o libartshim.so artshim.c
 *
 * Two jobs, both of which bionic cannot do for us on a plain Linux host:
 *
 * 1. liblog sink.  Android has no logd here, and liblog's "already have a
 *    log" fallbacks are compiled out, so every ART LOG()/CHECK() message is
 *    lost.  We format the message ourselves and send one datagram per entry to
 *    /dev/socket/logdw, where the Rust `raydo-art` logd records structured
 *    entries ({prio, tag, message}).  If the socket is absent the entry goes to
 *    fd 2 instead, so a bare `artroot`-style launch still shows the message.
 *
 * 2. Properties.  bionic 34 reads properties from /dev/__properties__ through
 *    `property_info` (a serialised trie written by init, which we do not run).
 *    We interpose the `__system_property_*` API and serve a table parsed from
 *    /data/raydo.properties (written by `raydo-art`, see src/props.rs) in the
 *    exact in-memory `prop_info` layout bionic exposes, so callers that read
 *    the struct directly (`__system_property_serial`, `pi->value`) also work.
 *
 * Fatal paths are NOT suppressed.  `__android_log_call_aborter` and
 * `__android_log_assert` are interposed only to route the final message into
 * the logd sink first (liblog has no working writer here), then they do what
 * bionic's default aborter does: raise SIGABRT.  A `CHECK` failure therefore
 * kills the process, exactly as on device; the launcher reads the recorded
 * fatal entry plus the signal and reports `ART_FATAL_CHECK`.
 *
 * 3. Priority adapter (W21).  Stock `init.rc` sets `RLIMIT_NICE=40`, which is
 *    what lets an app thread ask for a negative nice (e.g.
 *    `Process.setThreadPriority(THREAD_PRIORITY_DISPLAY)` = -4) or raise a
 *    thread back to nice 0 from nice 10.  An unprivileged Raydo host session has
 *    a hard limit of 0, and a user-namespace CAP_SYS_RESOURCE cannot raise it
 *    (the kernel checks the initial user namespace).  `setpriority` is
 *    therefore interposed for guest threads only: a negative nice is clamped
 *    to 0, and EACCES/EPERM from the kernel for a thread of this process or
 *    the guest is reported as success.  The app sees its priority-setting call
 *    succeed, exactly as on device, while nothing on the host is re-prioritised
 *    (the effective difference is that the priority is not lowered).  ESRCH
 *    and EINVAL remain errors, and a target outside the guest is refused.  No
 *    capability is added and the seccomp filter is unaffected; this is not a
 *    general errno-forgery switch (see docs/IMAGE_ABI_NOTEBOOK.md, W21).
 */
typedef unsigned long usize;
typedef __builtin_va_list va_list;
#define va_start(v, l) __builtin_va_start(v, l)
#define va_arg(v, t) __builtin_va_arg(v, t)
#define va_end(v) __builtin_va_end(v)

/* ---- raw syscalls (x86_64 / aarch64 generic numbers via asm registers) --- */
#define SIGABRT 6

#if defined(__x86_64__)
#define SYS_read 0
#define SYS_write 1
#define SYS_open 2
#define SYS_close 3
#define SYS_getpid 39
#define SYS_socket 41
#define SYS_connect 42
#define SYS_gettid 186
#define SYS_tgkill 234
#define SYS_getpriority 140
#define SYS_setpriority 141
#elif defined(__aarch64__)
#define SYS_read 63
#define SYS_write 64
#define SYS_getpid 172
#define SYS_close 57
#define SYS_tgkill 131
#define SYS_gettid 178
#define SYS_getpriority 141
#define SYS_setpriority 140
#define SYS_socket 198
#define SYS_connect 203
#define SYS_open 1024
#else
#error "artshim: unsupported architecture"
#endif

static long sys0(long n) {
  long r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n) : "rcx", "r11", "memory");
  return r;
}
static long sys1(long n, long a) {
  long r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a) : "rcx", "r11", "memory");
  return r;
}
static long sys3(long n, long a, long b, long c) {
  long r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c)
                   : "rcx", "r11", "memory");
  return r;
}
static long sys2(long n, long a, long b) {
  long r;
  __asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b) : "rcx", "r11", "memory");
  return r;
}
/* ---- small string builder ------------------------------------------------ */
struct sbuf { char b[2048]; usize n; };

static void sb_putc(struct sbuf *s, char c) { if (s->n + 1 < sizeof(s->b)) s->b[s->n++] = c; }
static void sb_puts(struct sbuf *s, const char *p) { if (!p) { sb_puts(s, "(null)"); return; } while (*p) sb_putc(s, *p++); }
struct fspec { int left, plus, space, alt, zero, width, prec; };

static void sb_pad(struct sbuf *s, char c, int n) { while (n-- > 0) sb_putc(s, c); }

static void sb_field(struct sbuf *s, const struct fspec *f, const char *pre, int pn,
                     int zeros, const char *body, int bn) {
  int total = pn + zeros + bn;
  int pad = f->width > total ? f->width - total : 0;
  if (!f->left && !f->zero) sb_pad(s, ' ', pad);
  for (int i = 0; i < pn; i++) sb_putc(s, pre[i]);
  if (!f->left && f->zero) sb_pad(s, '0', pad);
  sb_pad(s, '0', zeros);
  for (int i = 0; i < bn; i++) sb_putc(s, body[i]);
  if (f->left) sb_pad(s, ' ', pad);
}

static void sb_int(struct sbuf *s, struct fspec *f, unsigned long u, int neg, unsigned base,
                   int upper, char conv) {
  char t[72];
  char body[72];
  char pre[3];
  int n = 0, pn = 0;
  const char *dig = upper ? "0123456789ABCDEF" : "0123456789abcdef";
  unsigned long v = u;
  while (v) { t[n++] = dig[v % base]; v /= base; }
  if (f->prec < 0 && !n) t[n++] = '0';
  if (f->prec >= 0) f->zero = 0;
  if (neg) pre[pn++] = '-';
  else if (conv == 'd' && f->plus) pre[pn++] = '+';
  else if (conv == 'd' && f->space) pre[pn++] = ' ';
  if ((conv == 'x' && f->alt && u) || conv == 'p') { pre[pn++] = '0'; pre[pn++] = upper ? 'X' : 'x'; }
  int zeros = f->prec > n ? f->prec - n : 0;
  if (zeros > 4096) zeros = 4096;
  if (conv == 'o' && f->alt && !zeros && (!n || t[n - 1] != '0')) zeros = 1;
  for (int i = 0; i < n; i++) body[i] = t[n - 1 - i];
  sb_field(s, f, pre, pn, zeros, body, n);
}

static const double sb_p10[18] = {1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9,
                                  1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17};

static int sb_u64s(char *t, unsigned long v, int min) {
  char r[24];
  int n = 0, o = 0;
  while (v || n < min) { r[n++] = (char)('0' + v % 10); v /= 10; }
  while (n) t[o++] = r[--n];
  return o;
}

static int sb_fixed(char *t, int cap, double v, int prec, int alt) {
  int fp = prec > 17 ? 17 : prec;
  unsigned long ip = (unsigned long)v;
  unsigned long scale = (unsigned long)sb_p10[fp];
  double fr = (v - (double)ip) * sb_p10[fp];
  unsigned long fu = (unsigned long)fr;
  double rem = fr - (double)fu;
  unsigned long last = fp ? fu : ip;
  if (rem > 0.5 || (rem == 0.5 && (last & 1))) fu++;
  if (fu >= scale) { ip++; fu -= scale; }
  int n = sb_u64s(t, ip, 1);
  if (prec > 0 || alt) t[n++] = '.';
  if (fp > 0) n += sb_u64s(t + n, fu, fp);
  for (int i = fp; i < prec && n < cap; i++) t[n++] = '0';
  return n;
}

static int sb_norm(double *v) {
  int e = 0;
  if (*v == 0.0) return 0;
  while (*v >= 10.0) { *v /= 10.0; e++; }
  while (*v < 1.0) { *v *= 10.0; e--; }
  return e;
}

static int sb_expo(char *t, int cap, double v, int prec, int alt, int upper) {
  int fp = prec > 17 ? 17 : prec;
  int e = sb_norm(&v);
  if (v + 0.5 / sb_p10[fp] >= 10.0) { v /= 10.0; e++; }
  int n = sb_fixed(t, cap - 6, v, prec, alt);
  t[n++] = upper ? 'E' : 'e';
  t[n++] = e < 0 ? '-' : '+';
  n += sb_u64s(t + n, (unsigned long)(e < 0 ? -e : e), 2);
  return n;
}

static int sb_trim(char *t, int n) {
  int dot = -1, ex = n;
  for (int i = 0; i < n; i++) {
    if (t[i] == '.') dot = i;
    if (t[i] == 'e' || t[i] == 'E') { ex = i; break; }
  }
  if (dot < 0) return n;
  int end = ex;
  while (end > dot + 1 && t[end - 1] == '0') end--;
  if (end == dot + 1) end = dot;
  int k = end;
  for (int i = ex; i < n; i++) t[k++] = t[i];
  return k;
}

static void sb_float(struct sbuf *s, struct fspec *f, double v, char conv) {
  char t[96];
  char pre[1];
  int pn = 0, n = 0;
  int upper = conv == 'F' || conv == 'E' || conv == 'G';
  int prec = f->prec < 0 ? 6 : (f->prec > 60 ? 60 : f->prec);
  int neg = v < 0.0 || (v == 0.0 && 1.0 / v < 0.0);
  if (neg) v = -v;
  if (neg) pre[pn++] = '-';
  else if (f->plus) pre[pn++] = '+';
  else if (f->space) pre[pn++] = ' ';
  if (v != v || v > 1.7976931348623157e308) {
    const char *w = v != v ? (upper ? "NAN" : "nan") : (upper ? "INF" : "inf");
    while (w[n]) { t[n] = w[n]; n++; }
    f->zero = 0;
    sb_field(s, f, pre, pn, 0, t, n);
    return;
  }
  char c = (char)(conv | 0x20);
  if (c == 'f' && v >= 1e18) c = 'e';
  if (c == 'f') {
    n = sb_fixed(t, (int)sizeof(t), v, prec, f->alt);
  } else if (c == 'e') {
    n = sb_expo(t, (int)sizeof(t), v, prec, f->alt, upper);
  } else {
    int p = prec ? prec : 1;
    if (p > 17) p = 17;
    double m = v;
    int x = sb_norm(&m);
    if (v != 0.0 && m + 0.5 / sb_p10[p - 1] >= 10.0) x++;
    if (x < p && x >= -4 && v < 1e18) n = sb_fixed(t, (int)sizeof(t), v, p - 1 - x, f->alt);
    else n = sb_expo(t, (int)sizeof(t), v, p - 1, f->alt, upper);
    if (!f->alt) n = sb_trim(t, n);
  }
  sb_field(s, f, pre, pn, 0, t, n);
}

static int sb_num(const char **pp) {
  int v = 0;
  while (**pp >= '0' && **pp <= '9') {
    if (v < 100000) v = v * 10 + (**pp - '0');
    (*pp)++;
  }
  return v;
}

static void sb_fmt(struct sbuf *s, const char *fmt, va_list ap) {
  for (const char *p = fmt; *p; p++) {
    if (*p != '%') { sb_putc(s, *p); continue; }
    const char *start = p++;
    struct fspec f = {0, 0, 0, 0, 0, 0, -1};
    for (;; p++) {
      if (*p == '-') f.left = 1;
      else if (*p == '+') f.plus = 1;
      else if (*p == ' ') f.space = 1;
      else if (*p == '#') f.alt = 1;
      else if (*p == '0') f.zero = 1;
      else if (*p != '\'') break;
    }
    if (*p == '*') {
      int w = va_arg(ap, int);
      if (w < 0) { f.left = 1; w = w < -100000 ? 100000 : -w; }
      f.width = w;
      p++;
    } else {
      f.width = sb_num(&p);
    }
    if (*p == '.') {
      p++;
      if (*p == '*') {
        int q = va_arg(ap, int);
        f.prec = q < 0 ? -1 : q;
        p++;
      } else {
        f.prec = sb_num(&p);
      }
    }
    if (f.width > 4096) f.width = 4096;
    if (f.left) f.zero = 0;
    int len = 0;
    if (*p == 'h') { len = -1; p++; if (*p == 'h') { len = -2; p++; } }
    else if (*p == 'l') { len = 1; p++; if (*p == 'l') p++; }
    else if (*p == 'z' || *p == 't' || *p == 'j' || *p == 'q') { len = 1; p++; }
    else if (*p == 'L') { len = 2; p++; }
    switch (*p) {
      case 'd': case 'i': {
        long v = len >= 1 ? va_arg(ap, long) : (long)va_arg(ap, int);
        if (len == -1) v = (short)v;
        else if (len == -2) v = (signed char)v;
        unsigned long u = v < 0 ? 0UL - (unsigned long)v : (unsigned long)v;
        sb_int(s, &f, u, v < 0, 10, 0, 'd');
        break;
      }
      case 'u': case 'x': case 'X': case 'o': case 'b': {
        unsigned long u = len >= 1 ? va_arg(ap, unsigned long) : (unsigned long)va_arg(ap, unsigned int);
        if (len == -1) u = (unsigned short)u;
        else if (len == -2) u = (unsigned char)u;
        unsigned base = *p == 'u' ? 10 : (*p == 'o' ? 8 : (*p == 'b' ? 2 : 16));
        char conv = *p == 'o' ? 'o' : (base == 16 ? 'x' : 'u');
        sb_int(s, &f, u, 0, base, *p == 'X', conv);
        break;
      }
      case 'p': {
        unsigned long u = (unsigned long)va_arg(ap, void *);
        sb_int(s, &f, u, 0, 16, 0, 'p');
        break;
      }
      case 'f': case 'F': case 'e': case 'E': case 'g': case 'G': case 'a': case 'A': {
        double v;
        if (len == 2) {
#if defined(__x86_64__)
          v = (double)va_arg(ap, long double);
#else
          (void)va_arg(ap, long double);
          v = __builtin_nan("");
#endif
        } else {
          v = va_arg(ap, double);
        }
        char conv = *p == 'a' ? 'e' : (*p == 'A' ? 'E' : *p);
        sb_float(s, &f, v, conv);
        break;
      }
      case 's': {
        const char *str = va_arg(ap, const char *);
        if (!str) str = "(null)";
        int n = 0;
        while ((f.prec < 0 || n < f.prec) && n < 0x7fffffff && str[n]) n++;
        f.zero = 0;
        sb_field(s, &f, "", 0, 0, str, n);
        break;
      }
      case 'c': {
        char c = (char)va_arg(ap, int);
        f.zero = 0;
        sb_field(s, &f, "", 0, 0, &c, 1);
        break;
      }
      case 'n': (void)va_arg(ap, void *); break;
      case '%': sb_putc(s, '%'); break;
      case 0: for (const char *q = start; *q; q++) sb_putc(s, *q); p--; break;
      default: for (const char *q = start; q <= p; q++) sb_putc(s, *q); break;
    }
  }
}

/* ---- logd transport ------------------------------------------------------ */
#define AF_UNIX 1
#define SOCK_DGRAM 2

struct sockaddr_un {
  unsigned short sun_family;
  char sun_path[108];
};

/* ZPROD7: the sink path. `/dev/socket` is a *per-session bind mount* of a
 * zygote child (the keeper binds its own socket directory before it forks), so
 * the path is the only per-session fact the logger needs. The default is the
 * production one; a host test overrides it at build time (`-D`) to point the
 * shipped shim at throwaway sinks, which is the only way to exercise this code
 * outside a guest (no code path sets it at run time). */
#ifndef RAYDOART_LOGD_SOCK
#define RAYDOART_LOGD_SOCK "/dev/socket/logdw"
#endif

static int log_fd = -2; /* -2 = not tried, -1 = unavailable */
static long log_pid = -1; /* the process `log_fd` was resolved in (ZPROD7) */

/* ZDEFAULT1: forget the connection (and the process it belongs to) so the next
 * entry connects through *this* process's own `/dev/socket`. Exported for the
 * zygote child, which calls it right after it entered its own mount namespace
 * (`dev.acos.art.Nat.resetLogSink`, `ZygoteApp`). */
void raydoart_log_reset(void) {
  if (log_fd >= 0) sys1(SYS_close, log_fd);
  log_fd = -2;
  log_pid = -1;
}

static int log_socket(void) {
  /* ZPROD7/ZDEFAULT1: a fork child inherits the connected *descriptor*, not the
   * path. The keeper connects to its own sink before it forks, so a forked
   * app's entries went to the keeper's buffer instead of its session's
   * (measured: the flag-on `form-validation`, `w54-dialog-pixels` and
   * `w42-back-frame` gates failed at `assert_log` with an empty session log).
   *
   * The pid comparison below catches an ordinary fork, but it is NOT enough for
   * a zygote child: that child lives in its own pid namespace, where it is pid 2
   * exactly like the keeper in its own (ZPROD7's check therefore never fired;
   * proven with a `getpid` trace: one resolve, pid=2, for keeper and child).
   * The authoritative signal is `raydoart_log_reset()`, called by the child once
   * its mount namespace is its own. A failed connect is not sticky: the next
   * entry retries, so an entry written before the session launcher bound its
   * sink is lost, not the whole stream. */
  long pid = sys0(SYS_getpid);
  if (pid != log_pid) {
    if (log_fd >= 0) sys1(SYS_close, log_fd);
    log_fd = -2;
    log_pid = pid;
  }
  if (log_fd >= 0) return log_fd;
  long fd = sys3(SYS_socket, AF_UNIX, SOCK_DGRAM, 0);
  if (fd < 0) { log_fd = -1; return -1; }
  struct sockaddr_un sa;
  const char *path = RAYDOART_LOGD_SOCK;
  usize i = 0;
  sa.sun_family = AF_UNIX;
  while (path[i] && i + 1 < sizeof(sa.sun_path)) { sa.sun_path[i] = path[i]; i++; }
  sa.sun_path[i] = 0;
  if (sys3(SYS_connect, fd, (long)&sa, (long)sizeof(sa)) < 0) {
    sys1(SYS_close, fd);
    log_fd = -1;
    return -1;
  }
  log_fd = (int)fd;
  return log_fd;
}

/* frame: [prio u8][tag_len u16le][msg_len u16le][tag][msg] */
static void log_frame(int prio, const char *tag, const char *msg, usize mlen) {
  unsigned char frame[2 + 2 + 2 + 512 + 2048];
  usize tlen = 0;
  while (tag && tag[tlen] && tlen < 512) tlen++;
  if (mlen > sizeof(frame) - 6 - tlen) mlen = sizeof(frame) - 6 - tlen;
  frame[0] = (unsigned char)prio;
  frame[1] = (unsigned char)(tlen & 0xff);
  frame[2] = (unsigned char)(tlen >> 8);
  frame[3] = (unsigned char)(mlen & 0xff);
  frame[4] = (unsigned char)(mlen >> 8);
  for (usize i = 0; i < tlen; i++) frame[6 + i] = tag[i];
  for (usize i = 0; i < mlen; i++) frame[6 + tlen + i] = msg[i];
  usize total = 6 + tlen + mlen;
  int fd = log_socket();
  if (fd >= 0) {
    if (sys3(SYS_write, fd, (long)frame, (long)total) > 0) return;
  }
  /* Fallback: plain line on stderr so an un-served launch is still visible. */
  static const char pre[] = "\n[art] ";
  sys3(SYS_write, 2, (long)pre, (long)sizeof(pre) - 1);
  if (tlen) { sys3(SYS_write, 2, (long)tag, (long)tlen); sys3(SYS_write, 2, (long)": ", 2); }
  sys3(SYS_write, 2, (long)msg, (long)mlen);
  sys3(SYS_write, 2, (long)"\n", 1);
}

static void log_text(int prio, const char *tag, const char *msg) {
  usize n = 0;
  while (msg && msg[n]) n++;
  log_frame(prio, tag, msg, n);
}

static void log_vfmt(int prio, const char *tag, const char *fmt, va_list ap) {
  struct sbuf s;
  s.n = 0;
  sb_fmt(&s, fmt, ap);
  log_frame(prio, tag, s.b, s.n);
}

int __android_log_write(int prio, const char *tag, const char *msg) {
  log_text(prio, tag, msg);
  return 1;
}
int __android_log_print(int prio, const char *tag, const char *fmt, ...) {
  va_list ap; va_start(ap, fmt);
  log_vfmt(prio, tag, fmt, ap);
  va_end(ap);
  return 1;
}
int __android_log_vprint(int prio, const char *tag, const char *fmt, va_list ap) {
  log_vfmt(prio, tag, fmt, ap);
  return 1;
}
int __android_log_buf_write(int buf, int prio, const char *tag, const char *msg) {
  (void)buf;
  log_text(prio, tag, msg);
  return 1;
}
/* Raise SIGABRT on the calling thread, like bionic's abort().  Never returns
 * when the signal is delivered; the spin keeps freestanding control flow
 * defined if a handler somehow resumes us. */
static void shim_abort(void) {
  long pid = sys0(SYS_getpid);
  long tid = sys0(SYS_gettid);
  sys3(SYS_tgkill, pid, tid, SIGABRT);
  for (;;) {
  }
}

int __android_log_assert(const char *cond, const char *tag, const char *fmt, ...) {
  struct sbuf s;
  s.n = 0;
  sb_puts(&s, "assertion failed: ");
  sb_puts(&s, cond ? cond : "(null)");
  if (fmt) { sb_puts(&s, " "); va_list ap; va_start(ap, fmt); sb_fmt(&s, fmt, ap); va_end(ap); }
  log_frame(1 /* ANDROID_LOG_FATAL */, tag, s.b, s.n);
  shim_abort();
  return 1;
}

struct logmsg {
  unsigned long struct_size;
  int buffer_id;
  int priority;
  const char *tag;
  const char *file;
  unsigned line;
  const char *message;
};
int __android_log_write_log_message(struct logmsg *m) {
  if (!m) return -1;
  log_text(m->priority, m->tag, m->message);
  return 1;
}
int __android_log_logd_logger(const struct logmsg *m) {
  if (!m) return -1;
  log_text(m->priority, m->tag, m->message);
  return 1;
}
/* ART's LOG(FATAL)/CHECK path funnels here.  Record the message into the logd
 * sink (liblog cannot write here), then do what liblog's default aborter does:
 * die of SIGABRT.  Suppressing this hid a real fatal CHECK in earlier runs. */
void __android_log_call_aborter(const char *msg) {
  log_text(1, "art_aborter", msg ? msg : "(null)");
  shim_abort();
}

/* ---- properties ---------------------------------------------------------- */
#define PROP_VALUE_MAX 92
#define MAX_PROPS 128
#define ARENA_BYTES (MAX_PROPS * 160)
#define PROPS_PATH "/data/raydo.properties"

struct prop_info {
  unsigned int serial;
  char value[PROP_VALUE_MAX];
  char name[0];
};

static unsigned char arena[ARENA_BYTES];
static struct prop_info *props[MAX_PROPS];
static int nprops = -1; /* -1 = not loaded */
static usize props_cursor = 0;

static int streq(const char *a, const char *b) {
  while (*a && *a == *b) { a++; b++; }
  return *a == *b;
}

static void props_load(void) {
  if (nprops >= 0) return;
  nprops = 0;
  props_cursor = 0;
  static char file[1 << 15];
  long fd = sys3(SYS_open, (long)PROPS_PATH, 0, 0);
  if (fd < 0) return;
  long n = 0, r;
  while (n < (long)sizeof(file) - 1) {
    r = sys3(SYS_read, fd, (long)(file + n), (long)(sizeof(file) - 1 - n));
    if (r <= 0) break;
    n += r;
  }
  sys1(SYS_close, fd);
  file[n] = 0;

  char *p = file;
  while (*p && nprops < MAX_PROPS) {
    /* skip blank lines and comments */
    while (*p == '\n' || *p == '\r') p++;
    if (*p == '#' || !*p) { while (*p && *p != '\n') p++; continue; }
    char *line = p;
    while (*p && *p != '\n' && *p != '\r') p++;
    char *end = p;
    int last_line = (*end == 0);
    *end = 0;
    char *eq = line;
    while (*eq && *eq != '=') eq++;
    if (!*eq) continue;
    *eq = 0;
    const char *name = line;
    const char *value = eq + 1;
    usize nlen = 0; while (name[nlen]) nlen++;
    usize vlen = 0; while (value[vlen]) vlen++;
    usize need = (sizeof(struct prop_info) + nlen + 1 + 3) & ~(usize)3;
    if (props_cursor + need > ARENA_BYTES) break;
    struct prop_info *pi = (struct prop_info *)(arena + props_cursor);
    props_cursor += need;
    pi->serial = 1u; /* non-long: bits 24.. must stay clear (long-property flag) */
    for (usize i = 0; i < PROP_VALUE_MAX; i++) pi->value[i] = 0;
    if (vlen >= PROP_VALUE_MAX) vlen = PROP_VALUE_MAX - 1;
    for (usize i = 0; i < vlen; i++) pi->value[i] = value[i];
    pi->value[vlen] = 0;
    for (usize i = 0; i <= nlen; i++) pi->name[i] = name[i];
    props[nprops++] = pi;
    /* Advance past the line terminator we just overwrote. */
    if (last_line) break;
    p = end + 1;
  }
}

static struct prop_info *find_prop(const char *name) {
  props_load();
  if (!name) return 0;
  int count = __atomic_load_n(&nprops, __ATOMIC_ACQUIRE);
  for (int i = 0; i < count; i++)
    if (streq(props[i]->name, name)) return props[i];
  return 0;
}

int __system_property_get(const char *name, char *value) {
  struct prop_info *pi = find_prop(name);
  if (!pi) { if (value) value[0] = 0; return 0; }
  usize i = 0;
  while (i + 1 < PROP_VALUE_MAX && pi->value[i]) { value[i] = pi->value[i]; i++; }
  value[i] = 0;
  return (int)i;
}

const struct prop_info *__system_property_find(const char *name) {
  return find_prop(name);
}

unsigned int __system_property_serial(const struct prop_info *pi) {
  return pi ? pi->serial : 0;
}

void __system_property_read_callback(
    const struct prop_info *pi,
    void (*callback)(void *cookie, const char *name, const char *value,
                     unsigned int serial),
    void *cookie) {
  if (!pi || !callback) return;
  callback(cookie, pi->name, pi->value, pi->serial);
}

int __system_property_set(const char *name, const char *value) {
  props_load();
  if (!name || !*name) return -1;
  if (!value) value = "";
  usize nlen = 0; while (name[nlen]) nlen++;
  usize vlen = 0; while (value[vlen]) vlen++;
  if (nlen >= 32 || vlen >= PROP_VALUE_MAX) return -1;
  struct prop_info *pi = 0;
  int count = __atomic_load_n(&nprops, __ATOMIC_ACQUIRE);
  for (int i = 0; i < count; i++)
    if (streq(props[i]->name, name)) { pi = props[i]; break; }
  if (!pi) {
    usize need = (sizeof(struct prop_info) + nlen + 1 + 3) & ~(usize)3;
    if (count >= MAX_PROPS || props_cursor + need > ARENA_BYTES) return -1;
    pi = (struct prop_info *)(arena + props_cursor);
    props_cursor += need;
    for (usize i = 0; i < PROP_VALUE_MAX; i++) pi->value[i] = 0;
    for (usize i = 0; i < vlen; i++) pi->value[i] = value[i];
    for (usize i = 0; i <= nlen; i++) pi->name[i] = name[i];
    __atomic_store_n(&pi->serial, 1u, __ATOMIC_RELEASE);
    props[count] = pi;
    __atomic_store_n(&nprops, count + 1, __ATOMIC_RELEASE);
    return 0;
  }
  for (usize i = 0; i < PROP_VALUE_MAX; i++)
    __atomic_store_n(&pi->value[i], i < vlen ? value[i] : 0, __ATOMIC_RELAXED);
  unsigned int old = __atomic_load_n(&pi->serial, __ATOMIC_RELAXED);
  unsigned int next = ((old & 0x00FFFFFFu) + 1u) & 0x00FFFFFFu;
  if (next == 0) next = 1;
  __atomic_store_n(&pi->serial, next, __ATOMIC_RELEASE);
  return 0;
}

int __system_property_wait(const struct prop_info *pi, unsigned int old_serial,
                           unsigned int *new_serial, const void *timeout) {
  (void)timeout;
  if (pi) {
    if (new_serial) *new_serial = pi->serial;
    return pi->serial != old_serial;
  }
  return 0;
}

int __system_property_wait_any(unsigned int old_serial, unsigned int *new_serial,
                              const void *timeout) {
  (void)old_serial; (void)timeout;
  if (new_serial) *new_serial = 0;
  return 0;
}

int __system_property_foreach(
    int (*callback)(const struct prop_info *pi, void *cookie), void *cookie) {
  props_load();
  if (!callback) return -1;
  int count = __atomic_load_n(&nprops, __ATOMIC_ACQUIRE);
  for (int i = 0; i < count; i++)
    if (callback(props[i], cookie)) return i;
  return 0;
}

/* ---- priority adapter (see the header) ---------------------------------- */

/* bionic's errno accessor; resolved from the guest's libc.so at load time.
 * Weak so the same shim can be loaded by a host libc (tests) where the symbol
 * does not exist: errno is then simply not recorded, which is the documented
 * host-side test behaviour, never a guest path. */
extern int *__errno(void) __attribute__((weak));

static int self_in_guest_pidns(void) {
  long fd = sys3(SYS_open, (long)"/proc/self/status", 0, 0);
  if (fd < 0) return 0;
  char buf[1024];
  long n = sys3(SYS_read, fd, (long)buf, (long)sizeof(buf) - 1);
  sys1(SYS_close, fd);
  if (n <= 0) return 0;
  buf[n] = 0;
  for (long i = 0; i + 6 < n; i++) {
    if (i != 0 && buf[i] != '\n') continue;
    long j = i == 0 ? 0 : i + 1;
    if (buf[j] != 'N' || buf[j + 1] != 'S' || buf[j + 2] != 'p' ||
        buf[j + 3] != 'i' || buf[j + 4] != 'd' || buf[j + 5] != ':')
      continue;
    j += 6;
    int fields = 0, in_token = 0;
    while (j < n && buf[j] != '\n') {
      char c = buf[j++];
      if (c == ' ' || c == '\t') {
        in_token = 0;
      } else if (!in_token) {
        in_token = 1;
        fields++;
      }
    }
    return fields > 1;
  }
  return 0;
}

static int guest_thread_target(int which, int who) {
  if (which != 0) return 0;
  if (who == 0) return 1;
  if (who < 0) return 0;
  long tid = sys0(SYS_gettid);
  if (who == (int)tid) return 1;
  long pid = sys0(SYS_getpid);
  if (sys3(SYS_tgkill, pid, (long)who, 0) == 0) return 1;
  return self_in_guest_pidns();
}

#define VPRIO_SLOTS 128
static int vprio_tid[VPRIO_SLOTS];
static int vprio_nice[VPRIO_SLOTS];

static int guest_target_tid(int which, int who) {
  if (!guest_thread_target(which, who)) return -1;
  if (who == 0) return (int)sys0(SYS_gettid);
  if (who < 0) return -1;
  return who;
}

static int vprio_lookup(int tid, int *nice) {
  for (int i = 0; i < VPRIO_SLOTS; i++) {
    if (__atomic_load_n(&vprio_tid[i], __ATOMIC_ACQUIRE) == tid) {
      *nice = __atomic_load_n(&vprio_nice[i], __ATOMIC_RELAXED);
      return 1;
    }
  }
  return 0;
}

static void vprio_store(int tid, int nice) {
  if (tid <= 0) return;
  for (int i = 0; i < VPRIO_SLOTS; i++) {
    if (__atomic_load_n(&vprio_tid[i], __ATOMIC_ACQUIRE) == tid) {
      __atomic_store_n(&vprio_nice[i], nice, __ATOMIC_RELAXED);
      return;
    }
  }
  for (int i = 0; i < VPRIO_SLOTS; i++) {
    int zero = 0;
    if (__atomic_compare_exchange_n(&vprio_tid[i], &zero, tid, 0,
                                    __ATOMIC_ACQ_REL, __ATOMIC_RELAXED)) {
      __atomic_store_n(&vprio_nice[i], nice, __ATOMIC_RELAXED);
      return;
    }
  }
  __atomic_store_n(&vprio_tid[0], tid, __ATOMIC_RELAXED);
  __atomic_store_n(&vprio_nice[0], nice, __ATOMIC_RELAXED);
}

int setpriority(int which, int who, int prio) {
  static int clamped_once = 0;
  static int refused_once = 0;
  int requested = prio;
  int guest_target = guest_thread_target(which, who);
  int target_tid = guest_target_tid(which, who);
  if (prio < 0 && guest_target) {
    if (target_tid > 0) vprio_store(target_tid, requested < -20 ? -20 : requested);
    prio = 0;
    if (!clamped_once) {
      clamped_once = 1;
      __android_log_print(5, "RaydoPriority",
                          "setpriority(%d) clamped to 0 (host RLIMIT_NICE is below "
                          "stock init.rc's 40; guest-only adapter, W21)",
                          requested);
    }
  }
  long r = sys3(SYS_setpriority, which, who, prio);
  if (r == 0) {
    if (target_tid > 0 && requested >= 0) vprio_store(target_tid, requested > 19 ? 19 : requested);
    return 0;
  }
  long err = -r;
  if ((err == 1 || err == 13) && guest_target) {
    if (target_tid > 0) vprio_store(target_tid, requested < -20 ? -20 : requested);
    if (requested >= 0 && !refused_once) {
      refused_once = 1;
      __android_log_print(5, "RaydoPriority",
                          "setpriority(%d) refused with %s; reported success for a "
                          "guest thread (host RLIMIT_NICE limit)",
                          requested, err == 13 ? "EACCES" : "EPERM");
    }
    return 0;
  }
  if (__errno) *__errno() = (int) err;
  return -1;
}

int getpriority(int which, int who) {
  int tid = guest_target_tid(which, who);
  int nice = 0;
  if (tid > 0 && vprio_lookup(tid, &nice)) return nice;
  long r = sys2(SYS_getpriority, which, who);
  if (r < 0) {
    if (__errno) *__errno() = (int)-r;
    return -1;
  }
  return (int)r - 20;
}

extern void *dlsym(void *handle, const char *name);
#define RAYDO_RTLD_NEXT ((void *)-1L)

/* ---- JDWP control socket redirect (W-JDWP proof) -------------------------
 * Stock libadbconnection.so connects to the abstract socket @jdwp-control and
 * checks SO_PEERCRED against root/shell.  The guest runs in its own network
 * and user namespace, so redirect only that one connect() to the filesystem
 * socket the host bound at RAYDO_JDWP_SOCKET, and report uid 0 on that fd's
 * SO_PEERCRED.  Every other connect/getsockopt takes the normal path. */
extern char *getenv(const char *);

static int jdwp_fd = -1;
static long jdwp_pid = -1;

static int is_jdwp_control_addr(const void *addr, unsigned int len) {
  const struct sockaddr_un *un = (const struct sockaddr_un *)addr;
  static const char name[] = "jdwp-control";
  if (!addr || len < 15 || un->sun_family != AF_UNIX || un->sun_path[0] != 0) return 0;
  for (int i = 0; i < 12; i++)
    if (un->sun_path[1 + i] != name[i]) return 0;
  return 1;
}

int connect(int fd, const void *addr, unsigned int len) {
  if (is_jdwp_control_addr(addr, len)) {
    const char *path = getenv("RAYDO_JDWP_SOCKET");
    if (path && *path) {
      struct sockaddr_un red;
      red.sun_family = AF_UNIX;
      usize n = 0;
      while (path[n] && n + 1 < sizeof(red.sun_path)) {
        red.sun_path[n] = path[n];
        n++;
      }
      red.sun_path[n] = 0;
      long r = sys3(SYS_connect, fd, (long)&red, (long)(2 + n + 1));
      if (r < 0) {
        if (__errno) *__errno() = (int)-r;
        return -1;
      }
      jdwp_fd = fd;
      jdwp_pid = sys0(SYS_getpid);
      return 0;
    }
  }
  long r = sys3(SYS_connect, fd, (long)addr, (long)len);
  if (r < 0) {
    if (__errno) *__errno() = (int)-r;
    return -1;
  }
  return 0;
}

typedef int (*raydo_getsockopt_fn)(int, int, int, void *, unsigned int *);
static raydo_getsockopt_fn real_getsockopt_fn(void) {
  static raydo_getsockopt_fn fn = 0;
  if (!fn) fn = (raydo_getsockopt_fn)dlsym(RAYDO_RTLD_NEXT, "getsockopt");
  return fn;
}

int getsockopt(int fd, int level, int optname, void *optval, unsigned int *optlen) {
  raydo_getsockopt_fn fn = real_getsockopt_fn();
  if (!fn) {
    if (__errno) *__errno() = 38;
    return -1;
  }
  int rc = fn(fd, level, optname, optval, optlen);
  if (rc == 0 && fd == jdwp_fd && jdwp_pid == sys0(SYS_getpid) &&
      level == 1 /* SOL_SOCKET */ && optname == 17 /* SO_PEERCRED */ &&
      optval && optlen && *optlen >= 12) {
    struct raydo_ucred { int pid; unsigned int uid; unsigned int gid; };
    struct raydo_ucred *cr = (struct raydo_ucred *)optval;
    cr->pid = (int)sys0(SYS_getpid);
    cr->uid = 0;
    cr->gid = 0;
    *optlen = 12;
  }
  return rc;
}

int close(int fd) {
  if (fd == jdwp_fd) {
    jdwp_fd = -1;
    jdwp_pid = -1;
  }
  long r = sys1(SYS_close, fd);
  if (r < 0) {
    if (__errno) *__errno() = (int)-r;
    return -1;
  }
  return 0;
}

static volatile long long g_time_offset_ms = 0;

void raydoart_set_time_offset(long long offset_ms) {
  __atomic_store_n(&g_time_offset_ms, offset_ms, __ATOMIC_SEQ_CST);
}

static long long time_offset_ms(void) {
  return __atomic_load_n(&g_time_offset_ms, __ATOMIC_RELAXED);
}

struct raydo_timespec {
  long tv_sec;
  long tv_nsec;
};

struct raydo_timeval {
  long tv_sec;
  long tv_usec;
};

typedef int (*raydo_clock_gettime_fn)(int, struct raydo_timespec *);
typedef int (*raydo_gettimeofday_fn)(struct raydo_timeval *, void *);
typedef int (*raydo_timespec_get_fn)(struct raydo_timespec *, int);
typedef long (*raydo_time_fn)(long *);

static void time_set_errno(int err) {
  if (__errno) *__errno() = err;
}

static int raw_clock_gettime(int clk, struct raydo_timespec *tp) {
#if defined(__x86_64__)
  long r = sys2(228, (long)clk, (long)tp);
  if (r < 0) {
    time_set_errno((int)-r);
    return -1;
  }
  return 0;
#else
  (void)clk;
  (void)tp;
  time_set_errno(38);
  return -1;
#endif
}

static int raw_gettimeofday(struct raydo_timeval *tv, void *tz) {
#if defined(__x86_64__)
  long r = sys2(96, (long)tv, (long)tz);
  if (r < 0) {
    time_set_errno((int)-r);
    return -1;
  }
  return 0;
#else
  (void)tv;
  (void)tz;
  time_set_errno(38);
  return -1;
#endif
}

static raydo_clock_gettime_fn real_clock_gettime(void) {
  static raydo_clock_gettime_fn fn = 0;
  if (!fn) {
    fn = (raydo_clock_gettime_fn)dlsym(RAYDO_RTLD_NEXT, "clock_gettime");
    if (!fn) fn = raw_clock_gettime;
  }
  return fn;
}

static raydo_gettimeofday_fn real_gettimeofday(void) {
  static raydo_gettimeofday_fn fn = 0;
  if (!fn) {
    fn = (raydo_gettimeofday_fn)dlsym(RAYDO_RTLD_NEXT, "gettimeofday");
    if (!fn) fn = raw_gettimeofday;
  }
  return fn;
}

static int add_overflow(long long a, long long b, long long *out) {
  if (b > 0 && a > 9223372036854775807LL - b) return 1;
  if (b < 0 && a < (-9223372036854775807LL - 1) - b) return 1;
  *out = a + b;
  return 0;
}

static int shift_timespec(struct raydo_timespec *ts, long long offset_ms) {
  long long off_sec = offset_ms / 1000;
  long long off_nsec = (offset_ms % 1000) * 1000000LL;
  long long sec = 0;
  if (add_overflow((long long)ts->tv_sec, off_sec, &sec)) {
    time_set_errno(75);
    return -1;
  }
  long long nsec = (long long)ts->tv_nsec + off_nsec;
  if (nsec >= 1000000000LL) {
    nsec -= 1000000000LL;
    if (add_overflow(sec, 1, &sec)) {
      time_set_errno(75);
      return -1;
    }
  } else if (nsec < 0) {
    nsec += 1000000000LL;
    if (add_overflow(sec, -1, &sec)) {
      time_set_errno(75);
      return -1;
    }
  }
  ts->tv_sec = (long)sec;
  ts->tv_nsec = (long)nsec;
  return 0;
}

static int shift_timeval(struct raydo_timeval *tv, long long offset_ms) {
  long long off_sec = offset_ms / 1000;
  long long off_usec = (offset_ms % 1000) * 1000LL;
  long long sec = 0;
  if (add_overflow((long long)tv->tv_sec, off_sec, &sec)) {
    time_set_errno(75);
    return -1;
  }
  long long usec = (long long)tv->tv_usec + off_usec;
  if (usec >= 1000000LL) {
    usec -= 1000000LL;
    if (add_overflow(sec, 1, &sec)) {
      time_set_errno(75);
      return -1;
    }
  } else if (usec < 0) {
    usec += 1000000LL;
    if (add_overflow(sec, -1, &sec)) {
      time_set_errno(75);
      return -1;
    }
  }
  tv->tv_sec = (long)sec;
  tv->tv_usec = (long)usec;
  return 0;
}

int clock_gettime(int clk, struct raydo_timespec *tp) {
  raydo_clock_gettime_fn real = real_clock_gettime();
  long long offset = time_offset_ms();
  if (clk != 0 || offset == 0) return real(clk, tp);
  int rc = real(clk, tp);
  if (rc != 0) return rc;
  if (shift_timespec(tp, offset) != 0) {
    tp->tv_sec = 0;
    tp->tv_nsec = 0;
    return -1;
  }
  return 0;
}

int gettimeofday(struct raydo_timeval *tv, void *tz) {
  raydo_gettimeofday_fn real = real_gettimeofday();
  long long offset = time_offset_ms();
  if (offset == 0 || !tv) return real(tv, tz);
  struct raydo_timeval tmp;
  int rc = real(&tmp, tz);
  if (rc != 0) return rc;
  if (shift_timeval(&tmp, offset) != 0) return -1;
  *tv = tmp;
  return 0;
}

static long fallback_time(long *tloc) {
  struct raydo_timespec ts;
  if (real_clock_gettime()(0, &ts) != 0) return (long)-1;
  if (tloc) *tloc = ts.tv_sec;
  return ts.tv_sec;
}

long time(long *tloc) {
  static raydo_time_fn fn = 0;
  if (!fn) {
    fn = (raydo_time_fn)dlsym(RAYDO_RTLD_NEXT, "time");
    if (!fn) fn = fallback_time;
  }
  long long offset = time_offset_ms();
  if (offset == 0) return fn(tloc);
  struct raydo_timespec ts;
  if (real_clock_gettime()(0, &ts) != 0) return (long)-1;
  if (shift_timespec(&ts, offset) != 0) return (long)-1;
  if (tloc) *tloc = ts.tv_sec;
  return ts.tv_sec;
}

int timespec_get(struct raydo_timespec *ts, int base) {
  static raydo_timespec_get_fn fn = 0;
  if (!fn) fn = (raydo_timespec_get_fn)dlsym(RAYDO_RTLD_NEXT, "timespec_get");
  long long offset = time_offset_ms();
  if (base != 1) {
    if (fn) return fn(ts, base);
    return 0;
  }
  if (offset == 0 && fn) return fn(ts, base);
  if (real_clock_gettime()(0, ts) != 0) return 0;
  if (offset != 0 && shift_timespec(ts, offset) != 0) return 0;
  return 1;
}
