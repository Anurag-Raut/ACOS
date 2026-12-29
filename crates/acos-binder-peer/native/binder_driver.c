// binder_driver.c -- ACOS userspace binder DRIVER emulation for STOCK libbinder.
//
// Copied from research/art-feasibility/g-binder/native/binder_driver.c (E3G) and
// changed in three places, all of them the E3G "honest caveats" (E3G.md §5):
//
//   1. target translation: a BC_TRANSACTION to handle H now reaches the peer as
//      H's *peer node id*, not as the local handle number.  Without it a peer
//      with more than one service cannot tell which service was addressed
//      (E3G's peer had one, so it never noticed).
//   2. incoming transactions are only ever delivered to a thread that has
//      entered the binder looper (BC_ENTER_LOOPER/BC_REGISTER_LOOPER).  A
//      transacting thread can no longer steal a peer-initiated BR_TRANSACTION.
//   3. per-thread transaction-buffer lifetime: the buffer behind a delivered
//      BR_TRANSACTION belongs to the receiving thread; BC_FREE_BUFFER only
//      frees a buffer that thread owns.  This removes the "stray BC_REPLY /
//      already-freed buffer" race that made E3G's first reverse delivery fail
//      ~1 in 5 runs.
//
// The original header follows.
//
// binder_driver.c -- E3G: userspace binder DRIVER emulation for STOCK libbinder.
//
// Same shape as E2D's framework_shim.c (property table, default-namespace
// dlopen of libandroid_runtime.so, Java -> register_* bridge), except that the
// memfd that stands in for /dev/binder is no longer inert: BINDER_WRITE_READ is
// fully emulated, so unmodified libbinder (and therefore android.os.Binder,
// BinderProxy, ServiceManager, Parcel, Bundle) talks to a Rust peer over a unix
// socket instead of a kernel driver.
//
// Layers, bottom up:
//
//   1. transport  : SOCK_SEQPACKET-ish length-prefixed frames on a unix socket,
//                   plus SCM_RIGHTS for BINDER_TYPE_FD.  One reader thread
//                   demultiplexes replies (to the transacting thread) and
//                   incoming transactions (to a looper thread).
//   2. object table: flat_binder_object translation.  Incoming peer nodes become
//                   handles in our handle space; our local nodes (Java
//                   BBinder/JavaBBinder pointers) get a wire handle.  This is
//                   what makes readStrongBinder() return a BinderProxy and
//                   writeStrongBinder() a working reference.
//   3. driver     : BC_* parsing / BR_* synthesis, a bump+free-list allocator
//                   over the mmap'ed transaction buffer (the driver's half of
//                   the binder buffer), per-thread trees (looper state, pending
//                   BR_* output, in-flight reply slot).
//   4. substrate  : property table + framework natives (copied from E2D because
//                   bionic symbol lookup is namespace-scoped: one .so).
#define _GNU_SOURCE
// The driver is built for bionic inside the guest. The driver *core* (transport,
// object table, BC_*/BR_* handling) is plain Linux C and is also built for the
// host by `native/driver_test.c` (`ACOS_DRIVER_HOST_TEST`), which is how the
// delivery rules are tested without ART. The JNI bridge and the AndroidRuntime
// bootstrap are guest-only substrate and are compiled out of that host build;
// bionic's `jni.h`/`ucontext`/`ioctl` declarations differ from glibc's.
#ifndef ACOS_DRIVER_HOST_TEST
#include <jni.h>
#endif
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <signal.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>

#include <linux/android/binder.h>

#ifndef __NR_memfd_create
#define __NR_memfd_create 319
#endif
#ifndef MFD_CLOEXEC
#define MFD_CLOEXEC 0x0001U
#endif

#define BINDER_VM_SIZE (1024 * 1024 - 2 * 4096)
#define E3G_MAX_FRAME (256 * 1024)
#define E3G_MAX_SINGLE (128 * 1024)
#define E3G_FRAG_CHUNK (128 * 1024)
#define E3G_F_FRAG 0x100u
#define E3G_F_FRAG_NEXT 0x200u
#define E3G_MAX_TXN (1024 * 1024 - 3 * 4096 - 64)
#define E3G_MAX_TXN_ONEWAY ((E3G_MAX_TXN / 2) & ~7)
#define E3G_MAX_FD 16
#define E3G_MAX_SLOT 32
// Death registrations (`BC_REQUEST_DEATH_NOTIFICATION`): one per linkToDeath
// on a peer-owned binder, bounded like the kernel's.
#define E3G_MAX_DEATH 64

static int g_dbg = -1;
#define DBG(...)                                     \
    do {                                             \
        if (g_dbg < 0) g_dbg = getenv("E3G_DEBUG") != NULL; \
        if (g_dbg) {                                 \
            dprintf(2, "E3G: ");                     \
            dprintf(2, __VA_ARGS__);                 \
            dprintf(2, "\n");                        \
        }                                            \
    } while (0)
// Warnings are the driver's only diagnostic channel, and the guest's stderr is
// not always captured (a live session keeps a bounded tail, and the tail is
// dominated by whatever the app printed last). Mirror every warning into logd
// so a dropped callback always leaves a record an agent can read back with
// `acos_logs`; resolve the liblog symbol lazily so a host build of this file
// (the driver unit test) works without liblog.
static void logd_print(int prio, const char* fmt, va_list ap) {
    // `__android_log_vprint`, never `__android_log_print(prio, tag, fmt, ap)`:
    // the latter is variadic, so passing a `va_list` as its single vararg
    // consumes the *va_list pointer* as the first `%` argument and every later
    // argument out of whatever happens to be in the next register. The driver
    // used to do exactly that, and the logd copy of every warning with
    // arguments was garbage (`transaction buffer exhausted (139818998707856/
    // 139831030787232 used, -198541192 blocks)`) while the stderr copy was
    // correct. Evidence read back with `acos_logs` must be the real values.
    typedef int (*log_vprint_fn)(int, const char*, const char*, va_list);
    static log_vprint_fn log_vprint;
    if (log_vprint == NULL) {
        // Not cached when missing: liblog may only be loaded later (the driver
        // is LD_PRELOADed before libbinder pulls in liblog), and libbinder's
        // dependencies are not in the global symbol group, so `RTLD_DEFAULT`
        // alone would never find it.
        static void* log_so;
        if (log_so == NULL) {
            log_so = dlopen("liblog.so", RTLD_NOW | RTLD_NOLOAD);
            if (log_so == NULL) log_so = dlopen("liblog.so", RTLD_NOW | RTLD_GLOBAL);
        }
        if (log_so != NULL)
            log_vprint = (log_vprint_fn)dlsym(log_so, "__android_log_vprint");
        if (log_vprint == NULL)
            log_vprint = (log_vprint_fn)dlsym(RTLD_DEFAULT, "__android_log_vprint");
    }
    if (log_vprint != NULL) log_vprint(prio, "acos-binder", fmt, ap);
}

static void warn_log(const char* fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    dprintf(2, "E3G[warn]: ");
    vdprintf(2, fmt, ap);
    dprintf(2, "\n");
    va_end(ap);

    va_start(ap, fmt);
    logd_print(5 /* ANDROID_LOG_WARN */, fmt, ap);
    va_end(ap);
}

// Reference-model trace. The driver's *only* window into libbinder's half of the
// node-ref handshake is what libbinder acks (BC_INCREFS_DONE/BC_ACQUIRE_DONE)
// and what it answers (the F_REP to a delivery), and the guest's stderr is not
// captured for a live session. So the trace goes to logd and is switched on
// with E3G_DEBUG (which the launcher already forwards), never on by default.
static void trace_log(const char* fmt, ...) {
    static int on = -1;
    if (on < 0) on = getenv("E3G_DEBUG") != NULL;
    if (!on) return;
    va_list ap;
    va_start(ap, fmt);
    dprintf(2, "E3G: ");
    vdprintf(2, fmt, ap);
    dprintf(2, "\n");
    va_end(ap);
    va_start(ap, fmt);
    logd_print(4 /* ANDROID_LOG_DEBUG-connected: INFO */, fmt, ap);
    va_end(ap);
}

#define WARN(...)                        \
    do {                                 \
        warn_log(__VA_ARGS__);           \
    } while (0)
#define TRACE(...)                       \
    do {                                 \
        trace_log(__VA_ARGS__);          \
    } while (0)

// Crash reporter (defined next to the JNI bridge, below): the sandbox has no
// tombstoned, so a fault inside libbinder otherwise leaves no evidence at all.
static void* __attribute__((noinline)) crash_install(void);

// MPROC5b: the substrate (property table, framework natives, crash reporter,
// fd/ioctl interception) is bionic/JNI-specific and is left out of the host
// driver test (`native/driver_test.c` compiles the transport, object table and
// driver layers with E3G_HOST_TEST and drives the death paths directly). The
// guest build never defines it.
#ifndef E3G_HOST_TEST
// --------------------------------------------------------- (4) property table
// (see E2D §1: Build.VERSION.<clinit> indexes SUPPORTED_ABIS[0]; a failure is
// sticky and poisons Resources/ActivityThread/anything touching Build).
static const struct { const char* key; const char* value; } kProps[] = {
        {"ro.build.version.sdk", "34"},
        {"ro.build.version.release", "14"},
        {"ro.build.version.release_or_codename", "14"},
        {"ro.build.version.codename", "REL"},
        {"ro.build.version.all_codenames", "REL"},
        {"ro.build.version.preview_sdk", "0"},
        {"ro.build.version.min_supported_target_sdk", "23"},
        {"ro.build.version.security_patch", "2024-07-05"},
        {"ro.build.type", "userdebug"},
        {"ro.build.tags", "release-keys"},
        {"ro.build.characteristics", "nosdcard"},
        {"ro.debuggable", "1"},
        {"ro.product.device", "acos"},
        {"ro.product.model", "ACOS"},
        {"ro.product.brand", "acos"},
        {"ro.product.name", "acos"},
        {"ro.product.manufacturer", "acos"},
        {"ro.zygote", "zygote64"},
        {"ro.hardware", "ranchu"},
        {"debug.trace.atrace", "0"},
        {"persist.sys.locale", "en-US"},
        {"ro.kernel.qemu", "0"},
        {"dalvik.vm.dex2oat-filter", "verify"},
        {NULL, NULL},
};

int __system_property_get(const char* key, char* value) {
    for (int i = 0; kProps[i].key; i++) {
        if (strcmp(key, kProps[i].key) == 0) {
            size_t n = strlen(kProps[i].value);
            memcpy(value, kProps[i].value, n + 1);
            return (int)n;
        }
    }
    static int (*real)(const char*, char*);
    if (!real) real = dlsym(RTLD_NEXT, "__system_property_get");
    if (real) return real(key, value);
    value[0] = 0;
    return 0;
}

static struct { char name[128]; char value[128]; } g_fake_prop[64];
static int g_fake_prop_n;

static void* fake_prop_info(const char* key, const char* value) {
    if (g_fake_prop_n >= 64) return NULL;
    snprintf(g_fake_prop[g_fake_prop_n].name, sizeof(g_fake_prop[0].name), "%s", key);
    snprintf(g_fake_prop[g_fake_prop_n].value, sizeof(g_fake_prop[0].value), "%s", value);
    return &g_fake_prop[g_fake_prop_n++];
}

static int is_fake_prop(const void* pi) {
    return (const char*)pi >= (const char*)g_fake_prop &&
           (const char*)pi < (const char*)(g_fake_prop + 64);
}

const void* __system_property_find(const char* key) {
    for (int i = 0; kProps[i].key; i++)
        if (strcmp(key, kProps[i].key) == 0) return fake_prop_info(kProps[i].key, kProps[i].value);
    static const void* (*real)(const char*);
    if (!real) real = dlsym(RTLD_NEXT, "__system_property_find");
    return real ? real(key) : NULL;
}

void __system_property_read_callback(const void* pi,
                                    void (*callback)(void*, const char*, const char*, unsigned),
                                    void* cookie) {
    if (is_fake_prop(pi)) {
        const char* base = (const char*)pi;
        callback(cookie, base, base + 128, 1);
        return;
    }
    static void (*real)(const void*, void (*)(void*, const char*, const char*, unsigned), void*);
    if (!real) real = dlsym(RTLD_NEXT, "__system_property_read_callback");
    if (real) real(pi, callback, cookie);
}

__attribute__((constructor)) static void e3g_load_runtime(void) {
    crash_install();
    const char* list = getenv("E3G_LOAD");
    if (list == NULL) list = "libandroid_runtime.so";
    char buf[4096];
    snprintf(buf, sizeof(buf), "%s", list);
    for (char* save = NULL, *tok = strtok_r(buf, ":", &save); tok;
         tok = strtok_r(NULL, ":", &save)) {
        void* h = dlopen(tok, RTLD_NOW | RTLD_GLOBAL);
        if (h == NULL) WARN("dlopen(%s) FAILED: %s", tok, dlerror());
        else DBG("dlopen(%s) ok @%p", tok, h);
    }
}

#endif  // E3G_HOST_TEST

// ------------------------------------------------------------- (3) transport
// Wire protocol (see crates/acos-binder-peer/src/protocol.rs). F_HELLO is sent
// once by the driver right after it connects: `seq` = protocol version, `code` =
// this connection's process tag, `data` = the process name. F_REF is the peer's
// reference-count operation on a node the guest exported (the `F_REL`-style
// message: without it a node lives for the whole session even after the host
// dropped its last reference). F_DEATH says a synthetic node for another
// process's binder died.
enum {
    F_REQ = 1,
    F_RSP = 2,
    F_TXN = 3,
    F_REP = 4,
    F_HELLO = 5,
    F_REF = 6,
    F_DEATH = 7,
    F_UNREF = 8,
    F_IDENTITY = 9,
    F_KILL = 10
};
enum { REF_ACQUIRE = 1, REF_RELEASE = 2 };
// v4: the header's last 8 bytes carry the sender's pid and euid instead of
// being `reserved`. A v3 peer wrote zeros there, so a v4 driver reads them as
// the "unknown sender" a v3 build reported (`Binder.getCallingPid()` = 0) —
// nothing a v3 peer sends is misread. v5 adds driver -> peer `F_UNREF`.
// v6 adds the `F_IDENTITY` query/reply: the peer answers the host-visible pid
// read from SO_PEERCRED, which replaces the namespace-local getpid().
// v7 adds `F_KILL`: a cross-process signal request routed through the peer,
// because each guest process lives in its own PID namespace.
#define ACOS_WIRE_VERSION 7

// `F_RSP` flag (MPROC5b): the peer refused because the target process is dead.
// The caller must see `BR_DEAD_REPLY` (DeadObjectException), not the generic
// `BR_FAILED_REPLY`. No reply payload is carried.
#define E3G_RSP_DEAD 0x80000000u

struct fhdr {
    uint32_t type;
    uint32_t seq;
    uint32_t code;
    uint32_t flags;
    uint64_t target;       // REQ: target handle (u32); TXN: node id
    uint64_t data_size;
    uint64_t offsets_size;
    // v4 (BINDERPID): the sender's identity — the 8 bytes v3 called `reserved`.
    // TXN/RSP: what `binder_transaction_data.sender_pid/sender_euid` must say in
    // the guest (the peer fills them: `system_server` for a host delivery, the
    // calling app for a relayed guest -> guest transaction). REQ/REP: this
    // process's own pid/uid, evidence the peer never has to trust (it reads the
    // caller from SO_PEERCRED and the activity manager instead).
    uint32_t sender_pid;
    uint32_t sender_euid;
};

struct slot {
    int used;
    uint32_t seq;
    int done;
    uint8_t* data;
    size_t data_size;
    uint8_t* offs;
    size_t offs_size;
    uint32_t status;
    // F_RSP `flags` bits that belong in BR_REPLY (TF_STATUS_CODE): the data is
    // the status word libbinder wrote for a failed reply.
    uint32_t reply_flags;
    // v4: the sender identity carried by the F_RSP header, reported as
    // BR_REPLY's `binder_transaction_data.sender_pid/sender_euid` (BINDERPID).
    uint32_t sender_pid;
    uint32_t sender_euid;
    int dead;              // F_RSP with E3G_RSP_DEAD -> BR_DEAD_REPLY
    // Descriptors the peer sent with this reply (SCM_RIGHTS). They are owned by
    // this process until `build_reply` substitutes them into the reply
    // parcel's `BINDER_TYPE_FD` objects and closes them. Dropping them here
    // (the state before L1) left every reply-side fd object pointing at the
    // peer's number in *our* fd space: `dup()` of a random number, so
    // `stealReceiveChannel` returned PERMISSION_DENIED, and the guest logged
    // "BINDER_TYPE_FD in incoming parcel but no fd was received".
    int fds[E3G_MAX_FD];
    int nfds;
};

struct inq {
    struct inq* next;
    int fds[E3G_MAX_FD];
    int nfds;
    uint64_t target;
    uint32_t seq;
    uint32_t code;
    uint32_t flags;
    // v4: the sender identity carried by the F_TXN header (BINDERPID).
    uint32_t sender_pid;
    uint32_t sender_euid;
    uint64_t data_size, offs_size;
    uint8_t* data;
};

struct node {          // a local binder node we exported
    uint64_t binder;   // obj.binder == weakref ptr
    uint64_t cookie;   // obj.cookie == BBinder*
    uint32_t wire;     // handle number used on the wire
    // References to this node that the *remote* side holds, as reported by
    // F_REF. The kernel keeps the same two counters per node
    // (`internal_strong_refs` / `local_strong_refs`) and drops the node when the
    // last one goes away, sending BR_RELEASE + BR_DECREFS to the owner in the
    // process of doing it (`binder_dec_node` -> BINDER_WORK_NODE). The
    // transaction that first carried the object transfers one reference, so a
    // fresh node starts at one.
    int strong;
    // Set while the guest object is rooted by us (BR_INCREFS + BR_ACQUIRE
    // handed out) and the release commands have not been queued yet.
    int rooted;
};

// A BR_RELEASE + BR_DECREFS pair owed to the guest for a node whose last
// reference the host dropped. Node work belongs to the *process*, not to a
// thread (the kernel queues it on `proc->todo`), so whichever thread next reads
// from the driver delivers it: the object's owner is the process that exported
// it, and any of its threads can run the deref.
struct nodework {
    uint64_t binder;
    uint64_t cookie;
    uint32_t wire;
};

/// One reference of this process to a peer node, the kernel's `binder_ref`. The
/// handle number is the index in `g.handles` plus one, because handle 0 always
/// names the service manager. An entry with `peer_node == 0` is free, and the
/// next new reference takes the lowest free number, as the kernel does.
struct handle {
    uint64_t peer_node;
    int strong;
    int weak;
    /// Live transaction buffers that carry this handle.
    int buffers;
};

struct drv {
    int fd;            // memfd
    int sock;          // unix socket to the peer
    uint8_t* map;      // read-write alias of libbinder's read-only mapping
    size_t map_size;
    pthread_t reader;
    int reader_started;
    pthread_mutex_t mu;
    pthread_cond_t cv_txn;   // incoming transaction queued
    pthread_cond_t cv_own;   // the incoming-queue owner changed (CLOCK_MONOTONIC)
    pthread_cond_t cv_rsp;   // any reply slot filled
    pthread_cond_t cv_pid;   // F_IDENTITY reply arrived (CLOCK_MONOTONIC)
    pthread_cond_t cv_kill;  // F_KILL reply arrived (CLOCK_MONOTONIC)
    uint32_t host_pid;       // host-visible pid from F_IDENTITY; 0 = unknown
    uint32_t kill_seq;       // next F_KILL request sequence
    uint32_t kill_reply_seq; // sequence currently awaited
    int kill_pending;
    int kill_result;         // 0/errno, -1 while waiting
    struct inq *in_head, *in_tail;
    // BR_RELEASE + BR_DECREFS owed to the guest: node work is per process (the
    // kernel queues it on `proc->todo`), so any reading thread delivers it.
    struct nodework node_work[256];
    int n_node_work;
    struct slot slots[E3G_MAX_SLOT];
    struct node* nodes;
    int n_nodes, cap_nodes;
    struct handle* handles;
    int n_handles, cap_handles;
    uint32_t next_wire;
    // MPROC5b: `BC_REQUEST_DEATH_NOTIFICATION` registrations, keyed by our
    // local handle. A registration is one-shot: the kernel drops it when it
    // delivers `BR_DEAD_BINDER`, and the app answers `BC_DEAD_BINDER_DONE`.
    struct death_reg {
        int used;
        uint32_t handle;
        uint64_t cookie;
    } deaths[E3G_MAX_DEATH];
    // Cookies queued by `F_DEATH` and not yet handed to a looper thread. The
    // reader thread must not pend them itself: `T.pend` belongs to the thread
    // that will later read, and only a looper thread dispatches callbacks.
    uint64_t death_queue[E3G_MAX_DEATH];
    int death_head, death_tail, death_count;
};

static struct drv g;

#ifndef ACOS_DRIVER_HOST_TEST
// v6: every guest process has its own PID namespace and bwrap starts it at the
// same small pid, so namespace-local getpid() cannot distinguish two guest
// processes. The peer's pre-handshake identity (`F_IDENTITY` -> SO_PEERCRED)
// is the pid the system side records and the number Process.myPid() must
// return. libc's getpid (and the PLT references in libjavacore/libbinder) are
// interposed here so Process.myPid() and IPCThreadState::mCallingPid agree.
// Self-directed kill/tgkill/setpgid still need the namespace-local pid because
// the kernel resolves pids in the caller's namespace.
static int send_frame(uint32_t type, uint32_t seq, uint32_t code, uint32_t flags, uint64_t target,
                      const void* data, size_t dsize, const void* offs, size_t osize, int* fds,
                      int nfds);

static int peer_kill(uint32_t pid, int sig) {
  struct timespec until;
  clock_gettime(CLOCK_MONOTONIC, &until);
  until.tv_sec += 2;
  pthread_mutex_lock(&g.mu);
  if (g.kill_pending || g.sock < 0) {
    pthread_mutex_unlock(&g.mu);
    return EAGAIN;
  }
  uint32_t seq = ++g.kill_seq;
  g.kill_pending = 1;
  g.kill_reply_seq = seq;
  g.kill_result = -1;
  pthread_mutex_unlock(&g.mu);
  if (send_frame(F_KILL, seq, pid, (uint32_t)sig, 0, NULL, 0, NULL, 0, NULL, 0) != 0) {
    pthread_mutex_lock(&g.mu);
    g.kill_pending = 0;
    g.kill_result = -1;
    pthread_mutex_unlock(&g.mu);
    return EIO;
  }
  pthread_mutex_lock(&g.mu);
  while (g.kill_result < 0 && g.kill_pending) {
    if (pthread_cond_timedwait(&g.cv_kill, &g.mu, &until) == ETIMEDOUT) break;
  }
  int result = g.kill_result;
  g.kill_pending = 0;
  g.kill_result = -1;
  pthread_mutex_unlock(&g.mu);
  return result < 0 ? EIO : result;
}

static pid_t raw_self_pid(void) {
    return (pid_t)syscall(__NR_getpid);
}

static pid_t raw_self_tid(void) {
    return (pid_t)syscall(__NR_gettid);
}

pid_t getpid(void) {
    uint32_t host = __atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE);
    return host != 0 ? (pid_t)host : raw_self_pid();
}

int kill(pid_t pid, int sig) {
    uint32_t host_pid = __atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE);
    if (pid > 0 && pid == (pid_t)host_pid)
        pid = raw_self_pid();
    if (pid > 0 && pid == raw_self_pid()) {
        // Seccomp denies kill(2). Route a self-signal through tgkill(2), which
        // is bounded to this process's thread group, so Process.killProcess()
        // ends the guest process as it does on a device.
        return (int)syscall(__NR_tgkill, pid, raw_self_tid(), sig);
    }
    if (pid > 0 && host_pid != 0 && g.sock >= 0) {
        int err = peer_kill((uint32_t)pid, sig);
        if (err == 0) return 0;
        errno = err;
        return -1;
    }
    return (int)syscall(__NR_kill, pid, sig);
}

int tgkill(int tgid, int tid, int sig) {
    if (tgid > 0 && tgid == (int)__atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE))
        tgid = (int)raw_self_pid();
    return (int)syscall(__NR_tgkill, tgid, tid, sig);
}

int setpgid(pid_t pid, pid_t pgid) {
    if (pid > 0 && pid == (pid_t)__atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE))
        pid = raw_self_pid();
    return (int)syscall(__NR_setpgid, pid, pgid);
}

pid_t getpgid(pid_t pid) {
    if (pid > 0 && pid == (pid_t)__atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE))
        pid = raw_self_pid();
    return (pid_t)syscall(__NR_getpgid, pid);
}
#endif  // !ACOS_DRIVER_HOST_TEST

// State every guest thread can touch at once, kept apart from `g.mu` (which is
// only the transport queues and reply slots):
//
//   * the node/handle tables -- any thread can export a local object or resolve
//     a peer node, and the looper thread resolves a node while the caller's
//     thread exports one;
//   * the transaction-buffer heap -- the caller's reply path (`build_reply`) and
//     the looper's delivery path (`deliver_incoming`) allocate at the same time,
//     and an unsynchronised bump pointer hands both the *same* memory (one
//     transaction's parcel overwrites the other while libbinder decodes it);
//   * the reply-side fd sets.
//
// No path takes `g.mu` while holding one of these, so there is no lock order to
// get wrong: they are always taken and released inside one function.
static pthread_mutex_t g_obj_mu = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_slab_mu = PTHREAD_MUTEX_INITIALIZER;
// Set while node work (BR_RELEASE/BR_DECREFS) is queued, so a looper thread
// that is parked waiting for an incoming transaction still wakes up for it: the
// kernel's `binder_wakeup_proc_ilocked` does the same for BINDER_WORK_NODE.
static volatile int g_node_pending;
// One thread at a time *owns* the incoming queue.
//
// The kernel gives a node **one** active async transaction at a time
// (`binder_node.has_async_transaction`): its queued work is executed in FIFO
// order by whichever thread is reading, and no second thread interleaves. A
// userspace driver that let two reader threads pop one transaction each lost
// that order once the receiver posted both to its own looper thread from two
// different binder threads — measured with MPROC8: `scheduleCreateService` and
// `scheduleBindService` (sent create-first) reached `ActivityThread` as
// BIND_SERVICE then CREATE_SERVICE, so `Service.onBind` ran for a service that
// did not exist yet.
//
// The owner delivers one transaction per read (libbinder reads commands into a
// small fixed parcel, so two deliveries in one write leave the first one's tail
// unread and it never runs — measured with two ACTION_FOUND broadcasts queued in
// one turn) and keeps ownership until the queue is empty. Any other thread that
// finds work queued returns and lets the owner continue.
static volatile pid_t g_queue_owner;
// FLAKEFIX2: the owner's last delivery was a `oneway` transaction or one of the
// host's own deliveries (`E3G_TF_ORDERED`: the peer sends every `system -> app`
// callback as a synchronous frame, whatever the AIDL says), so the owner
// keeps the queue until it is *back in read*, i.e. until its handler returned.
//
// The owner used to give the queue up the moment it was empty, which is before
// the handler of the delivery it had just made ran (the handler runs in
// libbinder, after this ioctl returned). A second looper thread then took the
// next transaction while the first handler was still executing, and the two
// handlers raced: a broadcast and a NetworkCallback the host sent in that order
// (`net.wifi` disabling Wi-Fi) reached the app's looper in the scheduler's
// order, so `modfill-wifi`'s ordered log assertion failed one run in five. The
// kernel gives one node one active async transaction at a time and frees the
// next on `BC_FREE_BUFFER`; this driver's rule is stricter (one owner for the
// whole queue, which MPROC8 needed for cross-node ordering), so it must hold
// until the handler is done, not until the queue is empty.
//
// A plain `sync` delivery (a relayed app -> app call) does not extend the hold:
// its handler may transact back into this process (a callback that needs another
// looper thread), which the kernel serves with the waiting thread's transaction
// stack and this driver cannot. The host's deliveries never nest like that.
// Liveness: a handler that does not come back within `E3G_OWNER_LEASE_MS` loses
// the hold (another thread then delivers the next transaction, as before this
// change) -- a oneway handler that blocks on a later delivery must not wedge the
// guest.
#define E3G_TF_ORDERED 0x40000000u  // frame flag only: the host's delivery (never reaches libbinder)
static int g_owner_held;
static struct timespec g_owner_since;
#define E3G_OWNER_LEASE_MS 250

struct tstate {
    int is_looper;
    int reply_seq;         // seq we are waiting a reply for (-1 none)
    uint32_t reply_to_seq; // seq of the incoming TXN we must reply to
    int have_reply_to;
    uint8_t* pend;         // BR_* bytes not yet copied into read_buffer
    size_t pend_len, pend_cap;
};
static __thread struct tstate T;

static void pend_append(const void* p, size_t n) {
    if (T.pend_len + n > T.pend_cap) {
        size_t cap = T.pend_cap ? T.pend_cap * 2 : 256;
        while (cap < T.pend_len + n) cap *= 2;
        T.pend = realloc(T.pend, cap);
        T.pend_cap = cap;
    }
    memcpy(T.pend + T.pend_len, p, n);
    T.pend_len += n;
}

static void pend_cmd(uint32_t cmd) { pend_append(&cmd, 4); }

// Give the driver a strong+weak reference on a node it just exported, the way
// the kernel does when a node first becomes visible to another process.
//
// libbinder answers BR_INCREFS with `weakref->incWeak(this)` and BR_ACQUIRE
// with `((RefBase*)cookie)->incStrong(this)` (then acknowledges with
// BC_INCREFS_DONE / BC_ACQUIRE_DONE, which this driver ignores).  That is the
// ONLY thing that keeps a Java `Binder` alive while the peer holds a reference:
// `ibinderForJavaObject()` hands out an `sp<JavaBBinder>` that dies the moment
// `Parcel::writeStrongBinder()` returns, and `JavaBBinderHolder` only keeps a
// *weak* pointer.  Without these two commands BR_TRANSACTION.target.ptr /
// .cookie point at a dead JavaBBinder after the first write, so libbinder's
// `attemptIncStrong()` either fails (BR_REPLY with TF_STATUS_CODE, i.e.
// UNKNOWN_TRANSACTION) or, once the freed weakref_impl memory has been reused,
// succeeds against garbage and `cookie->transact()` faults -- the SIGSEGV seen
// in P2d.
static void node_ref_cmds(uint64_t weakref, uint64_t cookie) {
    // Ablation switch for the record: E3G_NO_NODE_REFS=1 restores the P2d
    // behaviour (no node rooting) so the crash is reproducible on demand.
    static int off = -1;
    if (off < 0) off = getenv("E3G_NO_NODE_REFS") != NULL;
    if (off) {
        DBG("node refs DISABLED (E3G_NO_NODE_REFS): %llx/%llx", (unsigned long long)weakref,
            (unsigned long long)cookie);
        return;
    }
    struct binder_ptr_cookie pc;
    pc.ptr = (binder_uintptr_t)weakref;
    pc.cookie = (binder_uintptr_t)cookie;
    uint32_t cmd = BR_INCREFS;
    pend_append(&cmd, 4);
    pend_append(&pc, sizeof(pc));
    cmd = BR_ACQUIRE;
    pend_append(&cmd, 4);
    pend_append(&pc, sizeof(pc));
    TRACE("tid=%d node refs: BR_INCREFS+BR_ACQUIRE weakref=%llx cookie=%llx",
          (int)syscall(__NR_gettid), (unsigned long long)weakref,
          (unsigned long long)cookie);
}

// The kernel's last-release half of the same handshake: BR_RELEASE makes
// libbinder drop the strong reference it took for BR_ACQUIRE (`decStrong`), and
// BR_DECREFS drops the weak one. libbinder queues both until its next write
// (`mPendingStrongDerefs`/`mPendingWeakDerefs`), so a node that is released and
// immediately re-exported still sees the release before the new acquire.
static void node_unref_cmds(uint64_t weakref, uint64_t cookie) {
    struct binder_ptr_cookie pc;
    pc.ptr = (binder_uintptr_t)weakref;
    pc.cookie = (binder_uintptr_t)cookie;
    uint32_t cmd = BR_RELEASE;
    pend_append(&cmd, 4);
    pend_append(&pc, sizeof(pc));
    cmd = BR_DECREFS;
    pend_append(&cmd, 4);
    pend_append(&pc, sizeof(pc));
    TRACE("tid=%d node unref: BR_RELEASE+BR_DECREFS weakref=%llx cookie=%llx",
          (int)syscall(__NR_gettid), (unsigned long long)weakref,
          (unsigned long long)cookie);
}

// ----------------------------------------------------------- (2) object table
/// Make room for one more `size`-byte element. Returns 0 when memory is
/// exhausted; the caller must then fail the transaction.
static int table_reserve(void** items, int count, int* cap, size_t size) {
    if (count < *cap) return 1;
    int want = *cap ? *cap * 2 : 256;
    void* grown = realloc(*items, (size_t)want * size);
    if (grown == NULL) return 0;
    *items = grown;
    *cap = want;
    return 1;
}

static uint32_t node_wire_for(uint64_t binder, uint64_t cookie) {
    // libbinder dispatches with `cookie` (the BBinder*), so that is the
    // identity that must be stable.  The `binder` weakref pointer can differ
    // between two writes of the same Java object (E3G saw this too); keying on
    // both produced two nodes with the same cookie, and an incoming
    // transaction could then target a stale weakref.
    pthread_mutex_lock(&g_obj_mu);
    for (int i = 0; i < g.n_nodes; i++)
        if (g.nodes[i].cookie == cookie) {
            // The object behind this cookie was re-created.  A Java `Binder`
            // only keeps a *weak* pointer to its `JavaBBinder`, and
            // `JavaBBinderHolder::get` allocates a new one whenever that pointer
            // no longer promotes (`android_util_Binder.cpp`); the new
            // `JavaBBinder` also has a new `RefBase::weakref_impl`, so the
            // node's cached `binder`/`cookie` now name a dead object.
            //
            // Delivering to them is a silent lost callback: libbinder runs
            // `((RefBase::weakref_type*)tr.target.ptr)->attemptIncStrong(this)`
            // and drops the transaction when that fails
            // (`IPCThreadState.cpp`), so the host queues a delivery the app never
            // sees.  The wire handle must stay (the remote side holds a
            // reference to *it*), so re-point the node at the object that is
            // registered now and root it exactly like a first export.
            if (g.nodes[i].binder != binder) {
                struct node* n = &g.nodes[i];
                WARN("node wire=%u cookie=%llx: object replaced, refreshing weakref "
                     "%llx -> %llx and re-rooting",
                     n->wire, (unsigned long long)cookie,
                     (unsigned long long)n->binder, (unsigned long long)binder);
                n->binder = binder;
                n->cookie = cookie;
                n->rooted = 1;
                node_ref_cmds(binder, cookie);
            }
            uint32_t wire = g.nodes[i].wire;
            pthread_mutex_unlock(&g_obj_mu);
            return wire;
        }
    if (!table_reserve((void**)&g.nodes, g.n_nodes, &g.cap_nodes, sizeof(*g.nodes))) {
        pthread_mutex_unlock(&g_obj_mu);
        WARN("ART_RESOURCE_LIMIT: no memory for a node (%d nodes)", g.n_nodes);
        return 0;
    }
    struct node* n = &g.nodes[g.n_nodes++];
    n->binder = binder;
    n->cookie = cookie;
    n->wire = g.next_wire++;
    n->strong = 1;   // the transaction that carries the object transfers one ref
    n->rooted = 1;
    uint32_t wire = n->wire;
    pthread_mutex_unlock(&g_obj_mu);
    TRACE("tid=%d node: local binder=%llx cookie=%llx -> wire=%u (nodes=%d)",
          (int)syscall(__NR_gettid), (unsigned long long)binder, (unsigned long long)cookie, wire,
          g.n_nodes);
    // Root the node before anybody can deliver to it (see node_ref_cmds).
    node_ref_cmds(binder, cookie);
    return wire;
}

// Resolve a wire handle to the object it names *now*.  A copy, not a pointer:
// another thread can refresh the node (see `node_wire_for`) between the lookup
// and the delivery, and a delivery must use the object that is current when it
// is built.
// One F_REF operation from the host: the remote side took (`REF_ACQUIRE`) or
// dropped (`REF_RELEASE`) a strong reference on the node behind `wire`. On the
// last drop the node is released exactly like the kernel releases one: the
// owner is told to drop its object (`BR_RELEASE` + `BR_DECREFS`) and the node's
// wire handle stops naming anything, so a transaction that is already in flight
// answers DEAD_OBJECT instead of reaching a stale object, and a later
// re-export creates a fresh node and roots the object that carries it then.
// A release the kernel defers: `binder_dec_node` runs `BR_RELEASE`/`BR_DECREFS`
// on the node's own thread **after** the transactions already queued for it.
// A userspace driver that dropped the node as soon as the peer's `F_REF`
// arrived would answer a delivery that is still queued with `DEAD_OBJECT`
// (measured: the geocoder's one-shot `IGeocodeListener.onResults` was released
// in the same turn, and the app never got the answer). Deferred releases are
// retried once the inbound queue no longer names that wire.
struct deferred_ref {
    uint32_t wire;
    uint32_t op;
};
static struct deferred_ref* g_deferred_refs;
static size_t g_deferred_head;
static size_t g_deferred_count;
static size_t g_deferred_cap;
static pthread_mutex_t g_deferred_drain_mu = PTHREAD_MUTEX_INITIALIZER;

// Append one deferred operation to the tail of the queue (caller holds
// `g_obj_mu`). Returns 0 on allocation failure; the caller must keep the node
// rooted and never apply a release immediately while a delivery is queued.
static int deferred_ref_enqueue_locked(uint32_t wire, uint32_t op) {
    if (g_deferred_head + g_deferred_count == g_deferred_cap) {
        if (g_deferred_head > 0) {
            if (g_deferred_count > 0)
                memmove(g_deferred_refs, g_deferred_refs + g_deferred_head,
                        g_deferred_count * sizeof(g_deferred_refs[0]));
            g_deferred_head = 0;
        }
        if (g_deferred_count == g_deferred_cap) {
            size_t next = g_deferred_cap ? g_deferred_cap * 2 : 64;
            if (next < g_deferred_cap ||
                next > ((size_t)-1) / sizeof(g_deferred_refs[0])) {
                return 0;
            }
            struct deferred_ref* grown =
                realloc(g_deferred_refs, next * sizeof(g_deferred_refs[0]));
            if (grown == NULL) return 0;
            g_deferred_refs = grown;
            g_deferred_cap = next;
        }
    }
    g_deferred_refs[g_deferred_head + g_deferred_count].wire = wire;
    g_deferred_refs[g_deferred_head + g_deferred_count].op = op;
    g_deferred_count++;
    return 1;
}

// Is a queued inbound transaction addressed at `wire`? (caller holds `g.mu`)
static int inbound_names_wire(uint32_t wire) {
    for (struct inq* q = g.in_head; q; q = q->next)
        if ((uint32_t)q->target == wire) return 1;
    return 0;
}

/// Returns 1 when the release was deferred because a delivery for `wire` is
/// still queued, 0 when it was applied (or nothing matched).
static int node_apply_ref(uint32_t wire, uint32_t op) {
    struct nodework work;
    int have_work = 0;
    pthread_mutex_lock(&g.mu);
    int inbound = inbound_names_wire(wire);
    pthread_mutex_unlock(&g.mu);
    if (op == REF_RELEASE && inbound) {
        // Keep the node rooted until the queued delivery has run. Never fall
        // through to an immediate release when the queue cannot grow.
        pthread_mutex_lock(&g_obj_mu);
        int queued = deferred_ref_enqueue_locked(wire, op);
        pthread_mutex_unlock(&g_obj_mu);
        if (!queued) {
            WARN("deferred node release queue allocation failed; wire %u stays rooted", wire);
        }
        TRACE("tid=%d node release wire=%u deferred (delivery queued, queued=%d)",
              (int)syscall(__NR_gettid), wire, queued);
        return 1;
    }
    pthread_mutex_lock(&g_obj_mu);
    for (int i = 0; i < g.n_nodes; i++) {
        struct node* n = &g.nodes[i];
        if (n->wire != wire) continue;
        if (op == REF_ACQUIRE) {
            n->strong++;
        } else if (op == REF_RELEASE) {
            if (n->strong > 0) n->strong--;
            if (n->strong == 0 && n->rooted) {
                work.binder = n->binder;
                work.cookie = n->cookie;
                work.wire = n->wire;
                have_work = 1;
                n->rooted = 0;
                // Drop the node: the wire no longer names an object.
                g.nodes[i] = g.nodes[--g.n_nodes];
            }
        }
        break;
    }
    if (have_work && g.n_node_work < (int)(sizeof(g.node_work) / sizeof(g.node_work[0])))
        g.node_work[g.n_node_work++] = work;
    else if (have_work)
        WARN("node release queue full (%d entries); wire %u not unrooted",
             g.n_node_work, wire);
    pthread_mutex_unlock(&g_obj_mu);
    if (have_work) {
        TRACE("tid=%d node release wire=%u weakref=%llx cookie=%llx", (int)syscall(__NR_gettid),
              work.wire, (unsigned long long)work.binder, (unsigned long long)work.cookie);
        // Wake a parked reader (the looper that owns the object).
        g_node_pending = 1;
        pthread_mutex_lock(&g.mu);
        pthread_cond_broadcast(&g.cv_txn);
        pthread_mutex_unlock(&g.mu);
    }
    return 0;
}

// Retry the releases that were deferred because a delivery was still queued for
// the node. Called on the reader side once the queue no longer names them.
//
// One pass processes only the entries present at its start, FIFO. A blocked
// entry is re-enqueued at the tail and is not revisited until the next turn, so
// it cannot starve ready entries behind it or spin on its own queued delivery.
static void drain_deferred_refs(void) {
    pthread_mutex_lock(&g_deferred_drain_mu);
    size_t turn;
    pthread_mutex_lock(&g_obj_mu);
    turn = g_deferred_count;
    pthread_mutex_unlock(&g_obj_mu);
    for (size_t i = 0; i < turn; i++) {
        uint32_t wire = 0, op = 0;
        int have = 0;
        pthread_mutex_lock(&g_obj_mu);
        if (g_deferred_count > 0) {
            wire = g_deferred_refs[g_deferred_head].wire;
            op = g_deferred_refs[g_deferred_head].op;
            g_deferred_head++;
            g_deferred_count--;
            if (g_deferred_count == 0) g_deferred_head = 0;
            have = 1;
        }
        pthread_mutex_unlock(&g_obj_mu);
        if (!have) break;
        (void)node_apply_ref(wire, op);
    }
    pthread_mutex_unlock(&g_deferred_drain_mu);
}

// Move every owed BR_RELEASE/BR_DECREFS into this thread's pending output.
static void drain_node_work(void) {
    struct nodework local[256];
    int n = 0;
    pthread_mutex_lock(&g_obj_mu);
    n = g.n_node_work;
    if (n > 0) {
        memcpy(local, g.node_work, sizeof(local[0]) * (size_t)n);
        g.n_node_work = 0;
        g_node_pending = 0;
    }
    pthread_mutex_unlock(&g_obj_mu);
    for (int i = 0; i < n; i++) node_unref_cmds(local[i].binder, local[i].cookie);
}

static int node_for_wire(uint32_t wire, struct node* out) {
    int found = 0;
    pthread_mutex_lock(&g_obj_mu);
    for (int i = 0; i < g.n_nodes; i++)
        if (g.nodes[i].wire == wire) {
            *out = g.nodes[i];
            found = 1;
            break;
        }
    pthread_mutex_unlock(&g_obj_mu);
    return found;
}

/// The local handle for `peer_node`, with one reference held for the transaction
/// buffer that carries it. Returns 0 only when memory is exhausted. The caller
/// must then fail the transaction, because handle 0 is the service manager.
static uint32_t handle_for_peer_node(uint64_t peer_node) {
    pthread_mutex_lock(&g_obj_mu);
    int at = -1;
    int vacant = -1;
    for (int i = 0; i < g.n_handles; i++) {
        if (g.handles[i].peer_node == peer_node) {
            at = i;
            break;
        }
        if (vacant < 0 && g.handles[i].peer_node == 0) vacant = i;
    }
    if (at < 0) {
        at = vacant;
        if (at < 0) {
            if (!table_reserve((void**)&g.handles, g.n_handles, &g.cap_handles,
                               sizeof(*g.handles))) {
                pthread_mutex_unlock(&g_obj_mu);
                WARN("ART_RESOURCE_LIMIT: no memory for a handle (%d handles)", g.n_handles);
                return 0;
            }
            at = g.n_handles++;
        }
        memset(&g.handles[at], 0, sizeof(g.handles[at]));
        g.handles[at].peer_node = peer_node;
    }
    g.handles[at].buffers++;
    pthread_mutex_unlock(&g_obj_mu);
    DBG("handle: peer node=%llx -> handle=%d", (unsigned long long)peer_node, at + 1);
    return (uint32_t)at + 1;
}

static uint64_t peer_node_for_handle(uint32_t h) {
    uint64_t peer = 0;
    pthread_mutex_lock(&g_obj_mu);
    if (h != 0 && h <= (uint32_t)g.n_handles) peer = g.handles[h - 1].peer_node;
    pthread_mutex_unlock(&g_obj_mu);
    return peer;
}

/// Drop the entry of a handle that has no reference left and return its peer
/// node, or 0 when the handle is still in use. The caller holds `g_obj_mu`.
static uint64_t handle_retire_locked(struct handle* x) {
    if (x->strong > 0 || x->weak > 0 || x->buffers > 0) return 0;
    uint64_t released = x->peer_node;
    x->peer_node = 0;
    return released;
}

/// Apply one `BC_*` reference command. Returns the peer node when this was the
/// last reference, so that the caller can tell the peer.
static uint64_t handle_apply_ref(uint32_t h, uint32_t cmd) {
    uint64_t released = 0;
    pthread_mutex_lock(&g_obj_mu);
    if (h != 0 && h <= (uint32_t)g.n_handles && g.handles[h - 1].peer_node != 0) {
        struct handle* x = &g.handles[h - 1];
        if (cmd == BC_INCREFS) {
            x->weak++;
        } else if (cmd == BC_ACQUIRE) {
            x->strong++;
        } else if (cmd == BC_RELEASE && x->strong > 0) {
            x->strong--;
            released = handle_retire_locked(x);
        } else if (cmd == BC_DECREFS && x->weak > 0) {
            x->weak--;
            released = handle_retire_locked(x);
        }
    }
    pthread_mutex_unlock(&g_obj_mu);
    return released;
}

// -------------------------------------------------- death notifications (MPROC5b)
// Stock libbinder asks for `BC_REQUEST_DEATH_NOTIFICATION(handle, cookie)` —
// the cookie is the `BpBinder*` it wants back in `BR_DEAD_BINDER`, and the
// handle is our local wire handle. The peer owns liveness (a node dies when the
// process that owns it disconnects), so the driver only remembers the
// registrations, turns `F_DEATH(target = peer node)` into one `BR_DEAD_BINDER`
// per registration with that exact cookie, and lets `BC_DEAD_BINDER_DONE` fall
// through (the registration is one-shot, as in the kernel).
static void request_death(uint32_t handle, uint64_t cookie) {
    for (int i = 0; i < E3G_MAX_DEATH; i++) {
        if (g.deaths[i].used && g.deaths[i].handle == handle && g.deaths[i].cookie == cookie)
            return;
    }
    for (int i = 0; i < E3G_MAX_DEATH; i++) {
        if (!g.deaths[i].used) {
            g.deaths[i].used = 1;
            g.deaths[i].handle = handle;
            g.deaths[i].cookie = cookie;
            DBG("death: handle=%u cookie=%llx registered", handle, (unsigned long long)cookie);
            return;
        }
    }
    WARN("death registration table full (handle %u cookie %llx)", handle,
         (unsigned long long)cookie);
}

static void clear_death(uint32_t handle, uint64_t cookie) {
    for (int i = 0; i < E3G_MAX_DEATH; i++) {
        if (g.deaths[i].used && g.deaths[i].handle == handle && g.deaths[i].cookie == cookie) {
            g.deaths[i].used = 0;
            DBG("death: handle=%u cookie=%llx cleared", handle, (unsigned long long)cookie);
            return;
        }
    }
}

// Queue one cookie for a looper thread. Caller holds `g.mu`.
static void queue_death(uint64_t cookie) {
    if (g.death_count >= E3G_MAX_DEATH) {
        WARN("death queue full, dropping cookie %llx", (unsigned long long)cookie);
        return;
    }
    g.death_queue[g.death_tail] = cookie;
    g.death_tail = (g.death_tail + 1) % E3G_MAX_DEATH;
    g.death_count++;
    pthread_cond_broadcast(&g.cv_txn);
}

// The peer reported that `node` died. Every local handle standing for that peer
// node loses its registrations, one `BR_DEAD_BINDER` each. Caller holds `g.mu`.
static int deaths_for_node(uint64_t node) {
    int queued = 0;
    for (int i = 0; i < g.n_handles; i++) {
        if (g.handles[i].peer_node != node) continue;
        uint32_t handle = (uint32_t)i + 1;
        for (int d = 0; d < E3G_MAX_DEATH; d++) {
            if (!g.deaths[d].used || g.deaths[d].handle != handle) continue;
            uint64_t cookie = g.deaths[d].cookie;
            g.deaths[d].used = 0;
            queue_death(cookie);
            queued++;
        }
    }
    DBG("death: node=%llx -> %d BR_DEAD_BINDER queued", (unsigned long long)node, queued);
    return queued;
}

// Rewrite the flat objects of a parcel in place.
//   dir 0: ours -> peer   (BINDER->HANDLE(wire), HANDLE->BINDER(peer node))
//   dir 1: peer -> ours   (BINDER(peer node)->HANDLE(ours), HANDLE(wire)->BINDER)
// fds[] collects BINDER_TYPE_FD payloads on the way out (dir 0); on the way in
// the received fds are substituted into the objects, in order.
static int send_frame(uint32_t type, uint32_t seq, uint32_t code, uint32_t flags, uint64_t target,
                      const void* data, size_t dsize, const void* offs, size_t osize, int* fds,
                      int nfds);

/// Drop the buffer reference of every handle in a received parcel, and tell the
/// peer about each handle that has no reference left.
static void release_object_handles(const uint8_t* data, const uint8_t* offs, size_t osize) {
    for (size_t i = 0; i + 8 <= osize; i += 8) {
        uint64_t off;
        struct flat_binder_object o;
        memcpy(&off, offs + i, 8);
        memcpy(&o, data + off, sizeof(o));
        if (o.hdr.type != BINDER_TYPE_HANDLE && o.hdr.type != BINDER_TYPE_WEAK_HANDLE) continue;
        uint64_t released = 0;
        pthread_mutex_lock(&g_obj_mu);
        if (o.handle != 0 && o.handle <= (uint32_t)g.n_handles) {
            struct handle* x = &g.handles[o.handle - 1];
            if (x->peer_node != 0 && x->buffers > 0) {
                x->buffers--;
                released = handle_retire_locked(x);
            }
        }
        pthread_mutex_unlock(&g_obj_mu);
        if (released != 0) send_frame(F_UNREF, 0, 0, 0, released, NULL, 0, NULL, 0, NULL, 0);
    }
}

/// Translate the binder objects of a parcel. Returns -1 when an object names
/// nothing on this side. The caller must then fail the transaction, as the kernel
/// does, because the raw number would name an unrelated object.
static int xform_objects(uint8_t* data, size_t dsize, uint8_t* offs, size_t osize, int dir,
                         int* fds, int* nfds) {
    if (osize == 0) return 0;
    if (osize % 8) {
        WARN("offsets_size %zu not a multiple of 8", osize);
        return -1;
    }
    size_t i;
    for (i = 0; i + 8 <= osize; i += 8) {
        uint64_t off;
        memcpy(&off, offs + i, 8);
        if (off + sizeof(struct flat_binder_object) > dsize) {
            WARN("object offset %llu out of range (data_size %zu)", (unsigned long long)off,
                 dsize);
            goto fail;
        }
        struct flat_binder_object* o = (struct flat_binder_object*)(data + off);
        switch (o->hdr.type) {
            case BINDER_TYPE_BINDER:
            case BINDER_TYPE_WEAK_BINDER: {
                uint32_t wire;
                if (o->binder == 0 && o->cookie == 0) {
                    // a null binder object: pass through unchanged
                    break;
                }
                if (dir == 0) {
                    wire = node_wire_for(o->binder, o->cookie);
                    if (wire == 0) goto fail;
                    o->hdr.type = (o->hdr.type == BINDER_TYPE_BINDER) ? BINDER_TYPE_HANDLE
                                                                     : BINDER_TYPE_WEAK_HANDLE;
                    o->binder = 0;
                    o->handle = wire;
                    o->cookie = 0;
                } else {
                    uint32_t h = handle_for_peer_node(o->binder);
                    if (h == 0) goto fail;
                    o->hdr.type = (o->hdr.type == BINDER_TYPE_BINDER) ? BINDER_TYPE_HANDLE
                                                                     : BINDER_TYPE_WEAK_HANDLE;
                    o->binder = 0;
                    o->handle = h;
                    o->cookie = 0;
                }
                break;
            }
            case BINDER_TYPE_HANDLE:
            case BINDER_TYPE_WEAK_HANDLE: {
                if (dir == 0) {
                    uint64_t peer = peer_node_for_handle(o->handle);
                    if (peer == 0) {
                        WARN("outgoing handle %u has no peer node", o->handle);
                        goto fail;
                    }
                    o->hdr.type = (o->hdr.type == BINDER_TYPE_HANDLE) ? BINDER_TYPE_BINDER
                                                                     : BINDER_TYPE_WEAK_BINDER;
                    o->binder = peer;
                    o->cookie = peer;
                } else {
                    struct node local;
                    if (!node_for_wire(o->handle, &local)) {
                        WARN("incoming handle %u is not a local node", o->handle);
                        goto fail;
                    }
                    o->hdr.type = (o->hdr.type == BINDER_TYPE_HANDLE) ? BINDER_TYPE_BINDER
                                                                     : BINDER_TYPE_WEAK_BINDER;
                    o->binder = local.binder;
                    o->cookie = local.cookie;
                }
                break;
            }
            case BINDER_TYPE_FD: {
                if (dir == 0) {
                    if (*nfds < E3G_MAX_FD) fds[(*nfds)++] = (int)o->handle;
                    else WARN("too many fds in one transaction");
                } else if (*nfds > 0) {
                    // received fds are consumed in order (see reader thread)
                    o->handle = (uint32_t)fds[0];
                    memmove(fds, fds + 1, sizeof(int) * (size_t)(*nfds - 1));
                    (*nfds)--;
                } else {
                    WARN("BINDER_TYPE_FD in incoming parcel but no fd was received");
                }
                break;
            }
            default:
                DBG("object type 0x%x not translated", o->hdr.type);
                break;
        }
    }
    return 0;
fail:
    if (dir == 1) release_object_handles(data, offs, i);
    return -1;
}

// ------------------------------------------------- (3) transaction-buffer heap
//
// FLAKEWIN: the heap is `txn_heap.c`, the one transaction-buffer heap for the
// driver *and* the host tests. It takes a leaf mutex because two binder threads
// allocate concurrently by design (the reply to a synchronous transaction is
// built on the thread blocked in `transact` and a peer-initiated
// `BR_TRANSACTION` on the receiving looper thread -- in a launch that is
// `addToDisplayAsUser`'s reply and `IWindow.dispatchAppVisibility`), and the
// lock-free bump allocator that used to live here handed both the same offset,
// so the second `memcpy` overwrote the first parcel in place
// (`ipcSetDataReference: unsupported type object ...`, `Adding window failed`).
//
// BINDERREF: that heap also *reclaims*. `BC_FREE_BUFFER` is the receiver's
// release of the buffer (`IPCThreadState::freeBuffer`, run from the received
// `Parcel`'s destructor), so from that point the bytes are free and the next
// transaction that fits takes them, as `binder_alloc_new_buf` does over
// `alloc->free_buffers`. Without it a session died once the bump pointer reached
// the 1 MB mapping (the 60-of-101 registration wall: every registered callback
// costs a transaction, and nothing was ever given back).
//
// Lock order: `txn_heap.c`'s mutex is a leaf. `g.mu` is never held across a
// `txn_alloc`/`txn_free` call (callers reach the heap after unlocking, or before
// taking it), so the two can never deadlock.
#include "txn_heap.h"

// -------------------------------------------------------------- socket frames
static void close_fds(const int* fds, int nfds) {
    for (int i = 0; i < nfds; i++)
        if (fds[i] >= 0) close(fds[i]);
}

static pthread_mutex_t g_send_mu = PTHREAD_MUTEX_INITIALIZER;

static int send_message(struct fhdr* h, const void* body, size_t blen, int* fds, int nfds) {
    struct iovec iov[2];
    int niov = 0;
    iov[niov].iov_base = h;
    iov[niov].iov_len = sizeof(*h);
    niov++;
    if (blen) {
        iov[niov].iov_base = (void*)body;
        iov[niov].iov_len = blen;
        niov++;
    }
    struct msghdr msg = {0};
    msg.msg_iov = iov;
    msg.msg_iovlen = (size_t)niov;
    char cbuf[CMSG_SPACE(sizeof(int) * E3G_MAX_FD)];
    memset(cbuf, 0, sizeof(cbuf));
    if (nfds > 0) {
        msg.msg_control = cbuf;
        msg.msg_controllen = CMSG_SPACE(sizeof(int) * (size_t)nfds);
        struct cmsghdr* c = CMSG_FIRSTHDR(&msg);
        c->cmsg_level = SOL_SOCKET;
        c->cmsg_type = SCM_RIGHTS;
        c->cmsg_len = CMSG_LEN(sizeof(int) * (size_t)nfds);
        memcpy(CMSG_DATA(c), fds, sizeof(int) * (size_t)nfds);
    }
    ssize_t n;
    do {
        n = sendmsg(g.sock, &msg, MSG_NOSIGNAL);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        WARN("sendmsg failed: %s", strerror(errno));
        return -1;
    }
    return 0;
}

static int send_frame(uint32_t type, uint32_t seq, uint32_t code, uint32_t flags, uint64_t target,
                      const void* data, size_t dsize, const void* offs, size_t osize, int* fds,
                      int nfds) {
    struct fhdr h = {0};
    h.type = type;
    h.seq = seq;
    h.code = code;
    h.flags = flags;
    h.target = target;
    h.data_size = dsize;
    h.offsets_size = osize;
    // v4/v6: this driver's own identity. After `F_IDENTITY` getpid() reports
    // the host-visible pid from SO_PEERCRED (the namespace-local pid is only
    // the fallback); the euid is the sandbox uid, so the peer still derives the
    // caller from the accepted socket and the activity manager. These fields
    // name the caller when one guest relays into another.
    h.sender_pid = (uint32_t)getpid();
    h.sender_euid = (uint32_t)geteuid();
    if (dsize > E3G_MAX_TXN || osize > E3G_MAX_TXN || dsize + osize > E3G_MAX_TXN) {
        WARN("transaction too large (%zu/%zu)", dsize, osize);
        return -1;
    }
    pthread_mutex_lock(&g_send_mu);
    int rc;
    if (dsize + osize <= E3G_MAX_SINGLE) {
        struct iovec iov[3];
        int niov = 0;
        iov[niov].iov_base = &h;
        iov[niov].iov_len = sizeof(h);
        niov++;
        if (dsize) {
            iov[niov].iov_base = (void*)data;
            iov[niov].iov_len = dsize;
            niov++;
        }
        if (osize) {
            iov[niov].iov_base = (void*)offs;
            iov[niov].iov_len = osize;
            niov++;
        }
        struct msghdr msg = {0};
        msg.msg_iov = iov;
        msg.msg_iovlen = (size_t)niov;
        char cbuf[CMSG_SPACE(sizeof(int) * E3G_MAX_FD)];
        memset(cbuf, 0, sizeof(cbuf));
        if (nfds > 0) {
            msg.msg_control = cbuf;
            msg.msg_controllen = CMSG_SPACE(sizeof(int) * (size_t)nfds);
            struct cmsghdr* c = CMSG_FIRSTHDR(&msg);
            c->cmsg_level = SOL_SOCKET;
            c->cmsg_type = SCM_RIGHTS;
            c->cmsg_len = CMSG_LEN(sizeof(int) * (size_t)nfds);
            memcpy(CMSG_DATA(c), fds, sizeof(int) * (size_t)nfds);
        }
        ssize_t n;
        do {
            n = sendmsg(g.sock, &msg, MSG_NOSIGNAL);
        } while (n < 0 && errno == EINTR);
        if (n < 0) WARN("sendmsg failed: %s", strerror(errno));
        rc = n < 0 ? -1 : 0;
    } else {
        size_t total = dsize + osize;
        uint8_t* payload = malloc(total);
        if (payload == NULL) {
            pthread_mutex_unlock(&g_send_mu);
            WARN("fragment buffer allocation failed (%zu bytes)", total);
            return -1;
        }
        if (dsize) memcpy(payload, data, dsize);
        if (osize) memcpy(payload + dsize, offs, osize);
        rc = 0;
        for (size_t sent = 0; sent < total && rc == 0;) {
            size_t chunk = total - sent < E3G_FRAG_CHUNK ? total - sent : E3G_FRAG_CHUNK;
            if (sent == 0) {
                struct fhdr first = h;
                first.type = type | E3G_F_FRAG;
                rc = send_message(&first, payload, chunk, fds, nfds);
            } else {
                struct fhdr next = {0};
                next.type = E3G_F_FRAG_NEXT;
                next.data_size = chunk;
                rc = send_message(&next, payload + sent, chunk, NULL, 0);
            }
            sent += chunk;
        }
        free(payload);
    }
    pthread_mutex_unlock(&g_send_mu);
    return rc;
}

static int read_full(int fd, void* buf, size_t n) {
    uint8_t* p = buf;
    while (n) {
        ssize_t r = read(fd, p, n);
        if (r == 0) return -1;
        if (r < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        p += r;
        n -= (size_t)r;
    }
    return 0;
}

static void dispatch_frame(uint32_t type, struct fhdr* h, uint8_t* payload, int* fds, int nfds);

static void* reader_main(void* arg) {
    (void)arg;
    // SOCK_SEQPACKET returns one whole frame per `recvmsg`; a buffer smaller
    // than the frame silently truncates it (the kernel then sets MSG_TRUNC) and
    // this reader used to `return` on that, killing every later binder
    // transaction and hanging the app's main thread. Size the buffer like the
    // host (`acos_binder_peer::protocol::read_frame`: HEADER_SIZE + MAX_FRAME)
    // so a legitimate reply (e.g. the 6.7 KB `InputDevice` + `KeyCharacterMap`
    // reply, W16) is delivered whole. The host rejects frames above MAX_FRAME,
    // so this cap matches the wire contract instead of a 4 KiB guess.
    size_t cap = sizeof(struct fhdr) + E3G_MAX_FRAME + 64;
    uint8_t* buf = malloc(cap);
    if (buf == NULL) {
        WARN("reader buffer allocation failed (%zu bytes)", cap);
        return NULL;
    }
    for (;;) {
        struct fhdr h;
        char cbuf[CMSG_SPACE(sizeof(int) * E3G_MAX_FD)];
        struct iovec iov = {buf, cap};
        struct msghdr msg = {0};
        msg.msg_iov = &iov;
        msg.msg_iovlen = 1;
        msg.msg_control = cbuf;
        msg.msg_controllen = sizeof(cbuf);
        ssize_t n;
        do {
            n = recvmsg(g.sock, &msg, MSG_WAITALL);
        } while (n < 0 && errno == EINTR);
        if (n < 0 || (size_t)n < sizeof(h)) {
            if (n <= 0) WARN("peer socket closed (%zd)", n);
            else WARN("short frame %zd", n);
            return NULL;
        }
        memcpy(&h, buf, sizeof(h));
        int fragmented = (h.type & E3G_F_FRAG) != 0;
        int fds[E3G_MAX_FD];
        int nfds = 0;
        for (struct cmsghdr* c = CMSG_FIRSTHDR(&msg); c; c = CMSG_NXTHDR(&msg, c)) {
            if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                int cnt = (int)((c->cmsg_len - CMSG_LEN(0)) / sizeof(int));
                if (cnt > E3G_MAX_FD) cnt = E3G_MAX_FD;
                memcpy(fds, CMSG_DATA(c), sizeof(int) * (size_t)cnt);
                nfds = cnt;
            }
        }
        if (msg.msg_flags & (MSG_TRUNC | MSG_CTRUNC)) {
            WARN("truncated message (flags 0x%x)", msg.msg_flags);
            close_fds(fds, nfds);
            return NULL;
        }
        if (!fragmented && (h.data_size > (uint64_t)n || h.offsets_size > (uint64_t)n ||
                            h.data_size + h.offsets_size + sizeof(h) > (uint64_t)n)) {
            WARN("truncated frame: sizes %llu/%llu got %zd", (unsigned long long)h.data_size,
                 (unsigned long long)h.offsets_size, n);
            close_fds(fds, nfds);
            return NULL;
        }
        if (fragmented) {
            if (h.data_size > E3G_MAX_TXN || h.offsets_size > E3G_MAX_TXN) {
                WARN("bad fragmented frame: sizes %llu/%llu", (unsigned long long)h.data_size,
                     (unsigned long long)h.offsets_size);
                close_fds(fds, nfds);
                return NULL;
            }
            uint64_t total = h.data_size + h.offsets_size;
            size_t have = (size_t)n - sizeof(h);
            if (total > E3G_MAX_TXN || total <= E3G_MAX_SINGLE || have > total ||
                (msg.msg_flags & (MSG_TRUNC | MSG_CTRUNC))) {
                WARN("bad fragmented frame: total %llu first chunk %zu",
                     (unsigned long long)total, have);
                close_fds(fds, nfds);
                return NULL;
            }
            uint8_t* acc = malloc((size_t)total + 16);
            if (acc == NULL) {
                WARN("fragment reassembly allocation failed (%llu bytes)",
                     (unsigned long long)total);
                close_fds(fds, nfds);
                return NULL;
            }
            memcpy(acc, buf + sizeof(h), have);
            while (have < total) {
                char ncbuf[CMSG_SPACE(sizeof(int) * E3G_MAX_FD)];
                struct iovec niov = {buf, cap};
                struct msghdr nmsg = {0};
                nmsg.msg_iov = &niov;
                nmsg.msg_iovlen = 1;
                nmsg.msg_control = ncbuf;
                nmsg.msg_controllen = sizeof(ncbuf);
                ssize_t m;
                do {
                    m = recvmsg(g.sock, &nmsg, MSG_WAITALL);
                } while (m < 0 && errno == EINTR);
                if (m < 0 || (size_t)m < sizeof(struct fhdr)) {
                    WARN("peer socket closed inside a fragmented frame (%zd)", m);
                    free(acc);
                    close_fds(fds, nfds);
                    return NULL;
                }
                for (struct cmsghdr* c = CMSG_FIRSTHDR(&nmsg); c; c = CMSG_NXTHDR(&nmsg, c)) {
                    if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS) {
                        int stray = (int)((c->cmsg_len - CMSG_LEN(0)) / sizeof(int));
                        int sfds[E3G_MAX_FD];
                        if (stray > E3G_MAX_FD) stray = E3G_MAX_FD;
                        memcpy(sfds, CMSG_DATA(c), sizeof(int) * (size_t)stray);
                        close_fds(sfds, stray);
                    }
                }
                struct fhdr nh;
                memcpy(&nh, buf, sizeof(nh));
                if (nh.type != E3G_F_FRAG_NEXT || nh.data_size == 0 ||
                    (size_t)m - sizeof(nh) != nh.data_size || nh.data_size > total - have ||
                    (nmsg.msg_flags & (MSG_TRUNC | MSG_CTRUNC))) {
                    WARN("fragment out of sequence (type 0x%x, %llu bytes)", nh.type,
                         (unsigned long long)nh.data_size);
                    free(acc);
                    close_fds(fds, nfds);
                    return NULL;
                }
                memcpy(acc + have, buf + sizeof(nh), (size_t)nh.data_size);
                have += (size_t)nh.data_size;
            }
            h.type &= ~E3G_F_FRAG;
            dispatch_frame(h.type, &h, acc, fds, nfds);
            free(acc);
            continue;
        }
        dispatch_frame(h.type, &h, buf + sizeof(h), fds, nfds);
    }
    return NULL;
}

static struct slot* slot_for(uint32_t seq) {
    for (int i = 0; i < E3G_MAX_SLOT; i++)
        if (g.slots[i].used && g.slots[i].seq == seq) return &g.slots[i];
    return NULL;
}

static void dispatch_frame(uint32_t type, struct fhdr* h, uint8_t* payload, int* fds, int nfds) {
    pthread_mutex_lock(&g.mu);
    switch (type) {
        case F_RSP: {
            struct slot* s = slot_for(h->seq);
            if (!s) {
                for (int i = 0; i < nfds; i++) close(fds[i]);
                pthread_mutex_unlock(&g.mu);
                WARN("reply for unknown seq %u", h->seq);
                return;
            }
            s->data = malloc((size_t)h->data_size + 8);
            s->offs = malloc((size_t)h->offsets_size + 8);
            memcpy(s->data, payload, (size_t)h->data_size);
            memcpy(s->offs, payload + h->data_size, (size_t)h->offsets_size);
            s->data_size = (size_t)h->data_size;
            s->offs_size = (size_t)h->offsets_size;
            s->status = h->code;
            s->reply_flags = h->flags & TF_STATUS_CODE;
            s->sender_pid = h->sender_pid;
            s->sender_euid = h->sender_euid;
            s->dead = (h->flags & E3G_RSP_DEAD) != 0;
            if (nfds > E3G_MAX_FD) nfds = E3G_MAX_FD;
            if (nfds > 0) memcpy(s->fds, fds, sizeof(int) * (size_t)nfds);
            s->nfds = nfds > 0 ? nfds : 0;
            if (g_dbg)
                dprintf(2, "E3G: RSP seq=%u data=%llu offs=%llu fds=%d first=%d\n", h->seq,
                        (unsigned long long)h->data_size, (unsigned long long)h->offsets_size,
                        s->nfds, s->nfds > 0 ? s->fds[0] : -1);
            s->done = 1;
            pthread_cond_broadcast(&g.cv_rsp);
            break;
        }
        case F_DEATH: {
            // MPROC5b: the peer owns liveness. One `BR_DEAD_BINDER` per
            // registration with the cookie libbinder handed the driver in
            // `BC_REQUEST_DEATH_NOTIFICATION` (its `BpBinder*`), which is
            // exactly what `IPCThreadState::executeCommand(BR_DEAD_BINDER)`
            // reads back before `proxy->sendObituary()`.
            (void)deaths_for_node(h->target);
            break;
        }
        case F_TXN: {
            struct inq* q = calloc(1, sizeof(*q));
            q->target = h->target;
            q->seq = h->seq;
            q->code = h->code;
            q->flags = h->flags;
            q->sender_pid = h->sender_pid;
            q->sender_euid = h->sender_euid;
            q->data_size = h->data_size;
            q->offs_size = h->offsets_size;
            q->data = malloc((size_t)h->data_size + 8);
            memcpy(q->data, payload, (size_t)h->data_size);
            // keep offsets right after data in the same allocation
            q->data = realloc(q->data, (size_t)h->data_size + (size_t)h->offsets_size + 16);
            memcpy(q->data + h->data_size, payload + h->data_size, (size_t)h->offsets_size);
            // incoming fds are consumed when the transaction is delivered
            q->nfds = nfds;
            memcpy(q->fds, fds, sizeof(int) * (size_t)nfds);
            if (g.in_tail) g.in_tail->next = q;
            else g.in_head = q;
            g.in_tail = q;
            pthread_cond_broadcast(&g.cv_txn);
            break;
        }
        case F_REF:
            // `target` is the driver wire handle, `code` the operation.
            pthread_mutex_unlock(&g.mu);
            (void)node_apply_ref((uint32_t)h->target, h->code);
            pthread_mutex_lock(&g.mu);
            break;
        case F_HELLO:
            // The peer answered our hello; the version negotiation happened at
            // connect time (see connect_peer), so this is informational.
            WARN("unexpected hello from peer (version %u, driver speaks %d)", h->seq,
                 ACOS_WIRE_VERSION);
            break;
        case F_IDENTITY: {
            __atomic_store_n(&g.host_pid, h->code, __ATOMIC_RELEASE);
            pthread_cond_broadcast(&g.cv_pid);
            TRACE("tid=%d identity: host pid=%u", (int)syscall(__NR_gettid), h->code);
            break;
        }
        case F_KILL: {
            if (g.kill_pending && h->seq == g.kill_reply_seq) {
                g.kill_result = (int)h->code;
                pthread_cond_broadcast(&g.cv_kill);
            }
            break;
        }
        default:
            WARN("unexpected frame type %u", type);
            break;
    }
    pthread_mutex_unlock(&g.mu);
}

static int connect_peer(void) {
    const char* path = getenv("E3G_SOCK");
    if (path == NULL) {
        WARN("E3G_SOCK not set");
        return -1;
    }
    int s = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
    if (s < 0) {
        WARN("socket: %s", strerror(errno));
        return -1;
    }
    struct sockaddr_un sa;
    memset(&sa, 0, sizeof(sa));
    sa.sun_family = AF_UNIX;
    snprintf(sa.sun_path, sizeof(sa.sun_path), "%s", path);
    if (connect(s, (struct sockaddr*)&sa, sizeof(sa)) != 0) {
        WARN("connect(%s): %s", path, strerror(errno));
        close(s);
        return -1;
    }
    g.sock = s;
    // Handshake before any other frame: `seq` = wire protocol version, `code` =
    // this connection's app process tag (a driver wire handle is only unique
    // inside its own process, so the peer needs the tag to route a delivery),
    // `data` = the process name. The peer must not send an `F_REF`/`F_DEATH`
    // (or use any later frame meaning) to a driver that does not speak it, and
    // this driver refuses to guess what an older peer means either.
    {
        const char* tag_env = getenv("ACOS_PROCESS_TAG");
        unsigned long tag = 0;
        if (tag_env != NULL && tag_env[0] != '\0') {
            char* end = NULL;
            unsigned long parsed = strtoul(tag_env, &end, 10);
            if (end != tag_env && *end == '\0' && parsed <= 63) {
                tag = parsed;
            } else {
                WARN("ACOS_PROCESS_TAG=%s is not a tag (0..63); using 0", tag_env);
            }
        }
        const char* name = getenv("ACOS_PROCESS_NAME");
        if (name == NULL) name = "primary";
        size_t nlen = strlen(name);
        if (nlen > 64) nlen = 64;
        if (send_frame(F_HELLO, ACOS_WIRE_VERSION, (uint32_t)tag, 0, 0, name, nlen, NULL, 0, NULL,
                       0) != 0) {
            WARN("hello to peer failed; the connection is unusable");
            close(s);
            g.sock = -1;
            return -1;
        }
        TRACE("tid=%d hello: wire protocol v%d tag=%lu name=%s", (int)syscall(__NR_gettid),
              ACOS_WIRE_VERSION, tag, name);
        if (send_frame(F_IDENTITY, 0, 0, 0, 0, NULL, 0, NULL, 0, NULL, 0) != 0)
            WARN("identity request to peer failed");
    }
    pthread_create(&g.reader, NULL, reader_main, NULL);
    g.reader_started = 1;
    {
        struct timespec until;
        clock_gettime(CLOCK_MONOTONIC, &until);
        until.tv_sec += 2;
        pthread_mutex_lock(&g.mu);
        while (__atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE) == 0) {
            if (pthread_cond_timedwait(&g.cv_pid, &g.mu, &until) == ETIMEDOUT) break;
        }
        uint32_t host_pid = __atomic_load_n(&g.host_pid, __ATOMIC_ACQUIRE);
        pthread_mutex_unlock(&g.mu);
        if (host_pid != 0) DBG("identity: host pid=%u", host_pid);
        else WARN("peer sent no host identity; using namespace-local pid");
    }
    DBG("connected to peer at %s", path);
    return 0;
}

// ---------------------------------------------------------------- (3) driver
static pthread_mutex_t g_start_mu = PTHREAD_MUTEX_INITIALIZER;
static uint32_t g_seq;

static void driver_init(int fd) {
    pthread_mutex_lock(&g_start_mu);
    if (g.fd == 0) {
        memset(&g, 0, sizeof(g));
        g.fd = fd;
        g.next_wire = 1;
        pthread_mutex_init(&g.mu, NULL);
        pthread_cond_init(&g.cv_txn, NULL);
        {
            pthread_condattr_t own_attr;
            pthread_condattr_init(&own_attr);
            pthread_condattr_setclock(&own_attr, CLOCK_MONOTONIC);
            pthread_cond_init(&g.cv_own, &own_attr);
            pthread_cond_init(&g.cv_pid, &own_attr);
            pthread_cond_init(&g.cv_kill, &own_attr);
            pthread_condattr_destroy(&own_attr);
        }
        pthread_cond_init(&g.cv_rsp, NULL);
        g.map = mmap(NULL, BINDER_VM_SIZE, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (g.map == MAP_FAILED) {
            WARN("mmap rw alias failed: %s", strerror(errno));
            g.map = NULL;
            g.map_size = 0;
        } else {
            g.map_size = BINDER_VM_SIZE;
        }
        // The first page is never handed out (offset 0 is also what libbinder's
        // `mObjects`/`data.ptr.buffer` report for "no buffer").
        txn_heap_init(g.map == NULL ? NULL : g.map + 4096,
                      g.map_size > 4096 ? g.map_size - 4096 : 0);
        connect_peer();
    }
    pthread_mutex_unlock(&g_start_mu);
}

static int emit_transaction(const struct binder_transaction_data* tr, int is_reply, uint32_t seq) {
    size_t dsize = (size_t)tr->data_size;
    size_t osize = (size_t)tr->offsets_size;
    size_t limit = (!is_reply && (tr->flags & TF_ONE_WAY)) ? E3G_MAX_TXN_ONEWAY : E3G_MAX_TXN;
    if (dsize > limit || osize > limit || dsize + osize > limit) {
        WARN("FAILED_TRANSACTION: transaction too large (%zu data + %zu offsets, limit %zu)",
             dsize, osize, limit);
        return -2;
    }
    uint8_t* data = malloc(dsize + 16);
    uint8_t* offs = malloc(osize + 16);
    if (dsize) memcpy(data, (const void*)(uintptr_t)tr->data.ptr.buffer, dsize);
    if (osize) memcpy(offs, (const void*)(uintptr_t)tr->data.ptr.offsets, osize);
    int fds[E3G_MAX_FD];
    int nfds = 0;
    if (xform_objects(data, dsize, offs, osize, 0, fds, &nfds) != 0) {
        free(data);
        free(offs);
        return -2;
    }
    // Dup the fds we hand to the peer: the peer owns the copies it receives.
    int dupfds[E3G_MAX_FD];
    int ndup = 0;
    for (int i = 0; i < nfds; i++) {
        int d = fcntl(fds[i], F_DUPFD_CLOEXEC, 0);
        if (d >= 0) dupfds[ndup++] = d;
        else WARN("dup fd %d failed: %s", fds[i], strerror(errno));
    }
    // A transaction to a remote peer node is addressed by the local handle
    // libbinder knows (BpBinder::mHandle).  The peer must see the *peer node
    // id* it handed us in the parcel object, not our private handle number.
    uint64_t target;
    if (is_reply) {
        target = 0;
    } else if (tr->target.handle == 0) {
        // `target.ptr` and `target.handle` are a union: reading `ptr` for a
        // BpBinder handle yields a non-zero value (handle in the low 32 bits),
        // so the handle must be checked first. Handle 0 is servicemanager.
        target = 0;
    } else {
        // A remote BpBinder; the peer must see the node id, not our handle.
        target = peer_node_for_handle(tr->target.handle);
        if (target == 0) {
            WARN("outgoing transaction to handle %u has no peer node",
                 tr->target.handle);
            for (int i = 0; i < ndup; i++) close(dupfds[i]);
            free(data);
            free(offs);
            return -2;
        }
    }
    uint32_t type = is_reply ? F_REP : F_REQ;
    int rc = send_frame(type, seq, tr->code, tr->flags, target, data, dsize, offs, osize, dupfds,
                        ndup);
    for (int i = 0; i < ndup; i++) close(dupfds[i]);
    free(data);
    free(offs);
    DBG("%s seq=%u code=%u flags=0x%x target=%llu size=%zu/%zu fds=%d",
        is_reply ? "REPLY" : "REQ", seq, tr->code, tr->flags, (unsigned long long)target, dsize,
        osize, nfds);
    if (is_reply)
        TRACE("tid=%d REPLY seq=%u flags=0x%x size=%llu/%llu", (int)syscall(__NR_gettid), seq,
              tr->flags, (unsigned long long)dsize, (unsigned long long)osize);
    return rc;
}

/// The transaction buffers that libbinder has not freed yet, both deliveries and
/// replies. As in the kernel, a buffer belongs to the process, so any thread can
/// free it. The object offsets stay here, because the free drops the handle
/// references that the buffer holds.
struct txnbuf {
    uint8_t* data;
    const uint8_t* offs;
    size_t osize;
};
static struct txnbuf* g_txnbufs;
static int g_n_txnbufs, g_cap_txnbufs;

/// Copy a received parcel into a new transaction buffer. Returns NULL when the
/// buffer space is exhausted.
static uint8_t* txn_buffer_new(const uint8_t* data, size_t dsize, const uint8_t* offs,
                               size_t osize) {
    uint8_t* buf = txn_alloc(dsize + 8 + osize + 8);
    if (buf == NULL) return NULL;
    uint8_t* obuf = buf + ((dsize + 7) & ~(size_t)7);
    memcpy(buf, data, dsize);
    if (osize) memcpy(obuf, offs, osize);
    pthread_mutex_lock(&g_slab_mu);
    int tracked = table_reserve((void**)&g_txnbufs, g_n_txnbufs, &g_cap_txnbufs,
                                sizeof(*g_txnbufs));
    if (tracked) g_txnbufs[g_n_txnbufs++] = (struct txnbuf){buf, obuf, osize};
    pthread_mutex_unlock(&g_slab_mu);
    if (tracked) return buf;
    txn_free(buf);
    return NULL;
}

/// `BC_FREE_BUFFER`: drop the handle references of the buffer and return its
/// space. A pointer that names no live buffer is ignored.
static void txn_buffer_free(uint8_t* p) {
    struct txnbuf found = {0};
    pthread_mutex_lock(&g_slab_mu);
    for (int i = 0; i < g_n_txnbufs; i++)
        if (g_txnbufs[i].data == p) {
            found = g_txnbufs[i];
            g_txnbufs[i] = g_txnbufs[--g_n_txnbufs];
            break;
        }
    pthread_mutex_unlock(&g_slab_mu);
    if (found.data == NULL) {
        DBG("BC_FREE_BUFFER %p ignored (not a live buffer)", (void*)p);
        return;
    }
    release_object_handles(found.data, found.offs, found.osize);
    txn_free(p);
}

// Deliver one queued incoming transaction as a BR_TRANSACTION into T.pend.
static int deliver_incoming(void) {
    struct inq* q = g.in_head;
    if (!q) return -1;
    g.in_head = q->next;
    if (!g.in_head) g.in_tail = NULL;
    if (!g.in_head) pthread_cond_broadcast(&g.cv_txn);
    struct node local;
    if (!node_for_wire((uint32_t)q->target, &local)) {
        // The node is gone (never exported, or released by the remote side).
        // The kernel answers such a transaction with BR_DEAD_REPLY on the
        // sender; a userspace driver must do the same, because a silently
        // dropped callback is indistinguishable from a callback the app
        // handled. `Binder.getCallingPid()`-style status replies are the
        // host's contract here: F_REP + TF_STATUS_CODE + DEAD_OBJECT (-32).
        pthread_mutex_unlock(&g.mu);
        WARN("incoming transaction seq=%u for unknown node %llu: answering DEAD_OBJECT",
             q->seq, (unsigned long long)q->target);
        // -32 = DEAD_OBJECT (binder/Status.h); the value libbinder reports to
        // the caller when the target's process/node is gone.
        uint32_t status = (uint32_t)-32;
        int err = send_frame(F_REP, q->seq, (uint32_t)status, TF_STATUS_CODE, 0, &status,
                             sizeof(status), NULL, 0, NULL, 0);
        if (err != 0) WARN("could not answer seq=%u with DEAD_OBJECT", q->seq);
        pthread_mutex_lock(&g.mu);
        g_owner_held = 0;
        free(q->data);
        free(q);
        return -1;
    }
    size_t dsize = (size_t)q->data_size, osize = (size_t)q->offs_size;
    int fds[E3G_MAX_FD];
    memcpy(fds, q->fds, sizeof(int) * (size_t)q->nfds);
    int nfds = q->nfds;
    uint8_t* offs = q->data + dsize;
    int hold = (q->flags & (TF_ONE_WAY | E3G_TF_ORDERED)) != 0;
    g_owner_held = hold;
    if (hold) clock_gettime(CLOCK_MONOTONIC, &g_owner_since);
    pthread_mutex_unlock(&g.mu);
    int invalid = xform_objects(q->data, dsize, offs, osize, 1, fds, &nfds) != 0;
    uint8_t* buf = invalid ? NULL : txn_buffer_new(q->data, dsize, offs, osize);
    if (buf == NULL) {
        uint32_t seq = q->seq;
        // ART_RESOURCE_LIMIT: named, not silent. The oneway delivery is dropped
        // (the kernel driver fails `binder_alloc_new_buf` the same way) and the
        // caller's frame counter records it.
        if (!invalid) {
            WARN("ART_RESOURCE_LIMIT: transaction buffer exhausted (need %zu of %zu)",
                 dsize + 8 + osize + 8, txn_heap_capacity());
            release_object_handles(q->data, offs, osize);
        }
        free(q->data);
        free(q);
        pthread_mutex_lock(&g.mu);
        // The kernel answers a transaction it cannot find a buffer for with
        // BR_FAILED_REPLY on the sender. Here the sender is the host, and the
        // driver has no reply slot of its own, so answer the F_TXN instead of
        // dropping it: a delivery the driver could not even copy is evidence,
        // never a silently lost callback. -12 = ENOMEM.
        pthread_mutex_unlock(&g.mu);
        WARN("incoming seq=%u (%zu+%zu bytes) cannot be delivered: answering %s", seq, dsize,
             osize, invalid ? "FAILED_TRANSACTION" : "NO_MEMORY");
        uint32_t status = invalid ? (uint32_t)-2147483646 : (uint32_t)-12;
        send_frame(F_REP, seq, status, TF_STATUS_CODE, 0, &status, sizeof(status), NULL, 0, NULL, 0);
        pthread_mutex_lock(&g.mu);
        g_owner_held = 0;
        return -1;
    }
    struct binder_transaction_data tr;
    memset(&tr, 0, sizeof(tr));
    tr.target.ptr = local.binder;
    tr.cookie = local.cookie;
    tr.code = q->code;
    tr.flags = q->flags & ~E3G_TF_ORDERED;
    // v4: `Binder.getCallingPid()`/`getCallingUid()` inside the app's
    // `onTransact` read exactly these two fields (`IPCThreadState::
    // executeCommand(BR_TRANSACTION)` -> `setCallingWorkSourceUid`). The peer
    // filled them from the F_TXN header: `system_server` for a host delivery,
    // the calling app's real uid/pid for a relayed guest -> guest transaction.
    tr.sender_pid = (int32_t)q->sender_pid;
    tr.sender_euid = q->sender_euid;
    tr.data_size = dsize;
    tr.offsets_size = osize;
    tr.data.ptr.buffer = (uintptr_t)buf;
    tr.data.ptr.offsets = (uintptr_t)buf + ((dsize + 7) & ~(size_t)7);
    uint32_t cmd = BR_TRANSACTION;
    pend_append(&cmd, 4);
    pend_append(&tr, sizeof(tr));
    T.reply_to_seq = q->seq;
    T.have_reply_to = 1;
    DBG("BR_TRANSACTION seq=%u code=%u flags=0x%x node=%llx/%llx size=%zu/%zu", q->seq, q->code,
        q->flags, (unsigned long long)local.binder, (unsigned long long)local.cookie, dsize, osize);
    TRACE("tid=%d deliver seq=%u wire=%u code=%u weakref=%llx cookie=%llx",
          (int)syscall(__NR_gettid), q->seq, (uint32_t)q->target, q->code,
          (unsigned long long)local.binder, (unsigned long long)local.cookie);
    free(q->data);
    free(q);
    pthread_mutex_lock(&g.mu);
    if (hold) clock_gettime(CLOCK_MONOTONIC, &g_owner_since);
    return 0;
}

static int build_reply(struct slot* s) {
    size_t dsize = s->data_size, osize = s->offs_size;
    int fds[E3G_MAX_FD];
    int nfds = s->nfds;
    if (nfds > 0) memcpy(fds, s->fds, sizeof(int) * (size_t)nfds);
    if (g_dbg)
        dprintf(2, "E3G: build_reply seq=%u fds=%d first=%d\n", s->seq, s->nfds,
                s->nfds > 0 ? s->fds[0] : -1);
    int invalid = xform_objects(s->data, dsize, s->offs, osize, 1, fds, &nfds) != 0;
    if (g_dbg) {
        for (size_t i = 0; i + 8 <= osize; i += 8) {
            uint64_t off;
            memcpy(&off, s->offs + i, 8);
            if (off + sizeof(struct flat_binder_object) > dsize) continue;
            struct flat_binder_object* o = (struct flat_binder_object*)(s->data + off);
            dprintf(2, "E3G: build_reply obj@%llu type=0x%x handle=%u binder=%llx\n",
                    (unsigned long long)off, o->hdr.type, o->handle,
                    (unsigned long long)o->binder);
        }
    }
    int keep = s->nfds;
    s->nfds = 0;
    uint8_t* buf = invalid ? NULL : txn_buffer_new(s->data, dsize, s->offs, osize);
    if (buf == NULL) {
        if (!invalid) {
            WARN("ART_RESOURCE_LIMIT: transaction buffer exhausted (need %zu of %zu)",
                 dsize + 8 + osize + 8, txn_heap_capacity());
            release_object_handles(s->data, s->offs, osize);
        }
        for (int i = 0; i < keep; i++) close(s->fds[i]);
        return -1;
    }
    struct binder_transaction_data tr;
    memset(&tr, 0, sizeof(tr));
    tr.target.ptr = 0;
    tr.cookie = 0;
    tr.code = 0;
    tr.flags = s->reply_flags;
    // v4: the reply's sender is the process that sent it (the host), the same
    // thing the kernel reports for BR_REPLY.
    tr.sender_pid = (int32_t)s->sender_pid;
    tr.sender_euid = s->sender_euid;
    tr.data_size = dsize;
    tr.offsets_size = osize;
    tr.data.ptr.buffer = (uintptr_t)buf;
    tr.data.ptr.offsets = (uintptr_t)buf + ((dsize + 7) & ~(size_t)7);
    uint32_t cmd = BR_REPLY;
    pend_append(&cmd, 4);
    pend_append(&tr, sizeof(tr));
    return 0;
}

static void handle_commands(const uint8_t* wbuf, size_t wsize) {
    size_t pos = 0;
    if (g_dbg < 0) g_dbg = getenv("E3G_DEBUG") != NULL;
    if (g_dbg) {
        char hex[3 * 64 + 1];
        int hn = 0;
        for (size_t i = 0; i < wsize && i < 64; i++)
            hn += snprintf(hex + hn, sizeof(hex) - (size_t)hn, "%02x", wbuf[i]);
        dprintf(2, "E3G: write_size=%zu bytes=%s\n", wsize, hex);
    }
    while (pos + 4 <= wsize) {
        uint32_t cmd;
        memcpy(&cmd, wbuf + pos, 4);
        pos += 4;
        switch (cmd) {
            case BC_TRANSACTION:
            case BC_REPLY: {
                if (pos + sizeof(struct binder_transaction_data) > wsize) {
                    WARN("truncated transaction command");
                    return;
                }
                struct binder_transaction_data tr;
                memcpy(&tr, wbuf + pos, sizeof(tr));
                pos += sizeof(tr);
                int is_reply = cmd == BC_REPLY;
                uint32_t seq;
                if (is_reply) {
                    if (!T.have_reply_to) {
                        WARN("BC_REPLY without an incoming transaction");
                        break;
                    }
                    seq = T.reply_to_seq;
                    T.have_reply_to = 0;
                    if (emit_transaction(&tr, 1, seq) == -2) {
                        uint32_t status = (uint32_t)-2147483646;
                        send_frame(F_REP, seq, status, TF_STATUS_CODE, 0, &status,
                                   sizeof(status), NULL, 0, NULL, 0);
                        pend_cmd(BR_FAILED_REPLY);
                        break;
                    }
                } else {
                    seq = __sync_add_and_fetch(&g_seq, 1);
                    if (tr.target.ptr == 0 && tr.target.handle == 0) {
                        // servicemanager: synchronous, need a reply slot
                    }
                    if (!(tr.flags & TF_ONE_WAY)) {
                        pthread_mutex_lock(&g.mu);
                        struct slot* s = NULL;
                        for (int i = 0; i < E3G_MAX_SLOT; i++)
                            if (!g.slots[i].used) {
                                s = &g.slots[i];
                                break;
                            }
                        if (s == NULL) {
                            pthread_mutex_unlock(&g.mu);
                            WARN("no free reply slot");
                            break;
                        }
                        memset(s, 0, sizeof(*s));
                        s->used = 1;
                        s->seq = seq;
                        pthread_mutex_unlock(&g.mu);
                        T.reply_seq = (int)seq;
                    }
                    if (emit_transaction(&tr, 0, seq) == -2) {
                        if (!(tr.flags & TF_ONE_WAY)) {
                            pthread_mutex_lock(&g.mu);
                            struct slot* failed = slot_for(seq);
                            if (failed != NULL) failed->used = 0;
                            pthread_mutex_unlock(&g.mu);
                            T.reply_seq = -1;
                        }
                        pend_cmd(BR_FAILED_REPLY);
                        break;
                    }
                }
                pend_cmd(BR_TRANSACTION_COMPLETE);
                break;
            }
            case BC_TRANSACTION_SG:
            case BC_REPLY_SG: {
                // The SG variant carries the same binder_transaction_data plus a
                // separate buffer for BINDER_TYPE_PTR objects; parcels below the
                // SG threshold never use it.  Handle the header half.
                if (pos + sizeof(struct binder_transaction_data_sg) > wsize) {
                    WARN("truncated SG command");
                    return;
                }
                struct binder_transaction_data_sg sg;
                memcpy(&sg, wbuf + pos, sizeof(sg));
                pos += sizeof(sg);
                DBG("SG transaction (buffers_size=%llu), treated as plain",
                    (unsigned long long)sg.buffers_size);
                struct binder_transaction_data tr = sg.transaction_data;
                int is_reply = cmd == BC_REPLY_SG;
                uint32_t seq = is_reply ? T.reply_to_seq : __sync_add_and_fetch(&g_seq, 1);
                if (is_reply) T.have_reply_to = 0;
                else if (!(tr.flags & TF_ONE_WAY)) {
                    pthread_mutex_lock(&g.mu);
                    for (int i = 0; i < E3G_MAX_SLOT; i++)
                        if (!g.slots[i].used) {
                            memset(&g.slots[i], 0, sizeof(g.slots[0]));
                            g.slots[i].used = 1;
                            g.slots[i].seq = seq;
                            break;
                        }
                    pthread_mutex_unlock(&g.mu);
                    T.reply_seq = (int)seq;
                }
                if (emit_transaction(&tr, is_reply, seq) == -2) {
                    if (is_reply) {
                        uint32_t status = (uint32_t)-2147483646;
                        send_frame(F_REP, seq, status, TF_STATUS_CODE, 0, &status,
                                   sizeof(status), NULL, 0, NULL, 0);
                    }
                    if (!is_reply && !(tr.flags & TF_ONE_WAY)) {
                        pthread_mutex_lock(&g.mu);
                        struct slot* failed = slot_for(seq);
                        if (failed != NULL) failed->used = 0;
                        pthread_mutex_unlock(&g.mu);
                        T.reply_seq = -1;
                    }
                    pend_cmd(BR_FAILED_REPLY);
                    break;
                }
                pend_cmd(BR_TRANSACTION_COMPLETE);
                break;
            }
            case BC_FREE_BUFFER: {
                uint64_t p;
                if (pos + 8 > wsize) return;
                memcpy(&p, wbuf + pos, 8);
                pos += 8;
                txn_buffer_free((uint8_t*)(uintptr_t)p);
                break;
            }
            case BC_INCREFS:
            case BC_ACQUIRE:
            case BC_RELEASE:
            case BC_DECREFS: {
                if (pos + 4 > wsize) return;
                uint32_t handle;
                memcpy(&handle, wbuf + pos, 4);
                pos += 4;
                DBG("BC_%s handle=%u", cmd == BC_ACQUIRE ? "ACQUIRE" : cmd == BC_RELEASE ? "RELEASE"
                                       : cmd == BC_INCREFS ? "INCREFS" : "DECREFS",
                    handle);
                uint64_t released = handle_apply_ref(handle, cmd);
                if (released != 0)
                    send_frame(F_UNREF, 0, 0, 0, released, NULL, 0, NULL, 0, NULL, 0);
                break;
            }
            case BC_INCREFS_DONE:
            case BC_ACQUIRE_DONE: {
                if (pos + 16 > wsize) return;
                struct binder_ptr_cookie pc;
                memcpy(&pc, wbuf + pos, sizeof(pc));
                pos += 16;
                // libbinder's acknowledgement of BR_INCREFS/BR_ACQUIRE is the
                // only proof that the object behind a node was actually
                // incWeak'ed/incStrong'ed. The kernel uses it to clear
                // `pending_*_ref` and to decide whether the node is rooted.
                TRACE("tid=%d node %s weakref=%llx cookie=%llx", (int)syscall(__NR_gettid),
                      cmd == BC_ACQUIRE_DONE ? "ACQUIRE_DONE" : "INCREFS_DONE",
                      (unsigned long long)pc.ptr, (unsigned long long)pc.cookie);
                break;
            }
            case BC_ATTEMPT_ACQUIRE: {
                if (pos + 12 > wsize) return;
                pos += 12;
                break;
            }
            case BC_ENTER_LOOPER:
            case BC_REGISTER_LOOPER:
                T.is_looper = 1;
                DBG("%s", cmd == BC_ENTER_LOOPER ? "BC_ENTER_LOOPER" : "BC_REGISTER_LOOPER");
                break;
            case BC_EXIT_LOOPER:
                T.is_looper = 0;
                break;
            case BC_REQUEST_DEATH_NOTIFICATION:
            case BC_CLEAR_DEATH_NOTIFICATION: {
                // `struct binder_handle_cookie { u32 handle; u64 cookie; }` is
                // packed, so the body is exactly 12 bytes. The cookie is the
                // `BpBinder*` libbinder wants back in `BR_DEAD_BINDER`.
                if (pos + 12 > wsize) return;
                uint32_t handle;
                uint64_t cookie;
                memcpy(&handle, wbuf + pos, 4);
                memcpy(&cookie, wbuf + pos + 4, 8);
                pos += 12;
                if (cmd == BC_REQUEST_DEATH_NOTIFICATION)
                    request_death(handle, cookie);
                else
                    clear_death(handle, cookie);
                break;
            }
            case BC_DEAD_BINDER_DONE: {
                // `IPCThreadState` answers every `BR_DEAD_BINDER` with this and
                // the pointer it was given. The registration is already gone
                // (one-shot, as in the kernel), so the command is consumed.
                if (pos + 8 > wsize) return;
                uint64_t cookie;
                memcpy(&cookie, wbuf + pos, 8);
                pos += 8;
                DBG("BC_DEAD_BINDER_DONE cookie=%llx", (unsigned long long)cookie);
                break;
            }
            default:
                WARN("unknown BC cmd 0x%x at %zu/%zu", cmd, pos - 4, wsize);
                return;
        }
    }
}

// Bytes one whole BR_* command occupies (header included), or 0 when the stream
// does not start with a complete command this driver emits.
static size_t br_cmd_len(const uint8_t* p, size_t avail) {
    if (avail < 4) return 0;
    uint32_t cmd;
    memcpy(&cmd, p, 4);
    switch (cmd) {
        case BR_TRANSACTION_COMPLETE:
        case BR_FAILED_REPLY:
        case BR_NOOP:
        case BR_SPAWN_LOOPER:
        case BR_DEAD_REPLY:
            return 4;
        case BR_DEAD_BINDER:
            // MPROC5b: the registered death cookie (`BpBinder*`).
            return 4 + sizeof(binder_uintptr_t);
        case BR_INCREFS:
        case BR_ACQUIRE:
        case BR_RELEASE:
        case BR_DECREFS:
            return 4 + sizeof(struct binder_ptr_cookie);
        case BR_TRANSACTION:
        case BR_REPLY:
            return 4 + sizeof(struct binder_transaction_data);
        default:
            return 0;
    }
}

static void flush_pend(struct binder_write_read* bwr) {
    size_t room = (size_t)bwr->read_size;
    // libbinder reads through one fixed 256-byte Parcel
    // (`IPCThreadState`: `mIn.setDataCapacity(256)`), and the kernel driver
    // never copies a *partial* command into it: a command either fits or stays
    // queued.  Copying `min(pend_len, room)` breaks that invariant, and the
    // leftover half-command is then read as a command on the next call:
    //
    //   E/IPCThreadState: *** BAD COMMAND -847180016 received from Binder driver
    //
    // K3e hit exactly this: `publishContentProviders` exports one binder per
    // provider, each export pends BR_INCREFS + BR_ACQUIRE (2 * 20 bytes), so a
    // process with 7 content providers pends 280 bytes into a 256-byte buffer
    // and the cut lands inside the 7th BR_INCREFS.  Copy whole commands only.
    size_t n = 0;
    while (n < T.pend_len) {
        size_t len = br_cmd_len(T.pend + n, T.pend_len - n);
        if (len == 0) {
            WARN("undecodable BR_* command at pend offset %zu of %zu", n, T.pend_len);
            break;
        }
        if (n + len > room) break;
        n += len;
    }
    if (n) {
        memcpy((void*)(uintptr_t)bwr->read_buffer, T.pend, n);
        memmove(T.pend, T.pend + n, T.pend_len - n);
        T.pend_len -= n;
    }
    bwr->read_consumed = n;
}

static int e3g_write_read(struct binder_write_read* bwr) {
    bwr->write_consumed = 0;
    bwr->read_consumed = 0;
    if (bwr->write_size) {
        handle_commands((const uint8_t*)(uintptr_t)bwr->write_buffer, (size_t)bwr->write_size);
        bwr->write_consumed = bwr->write_size;
    }
    if (bwr->read_size == 0) return 0;

    // Node work comes first, like `binder_thread_read` (which serves
    // `proc->todo` node work before it parks the thread): a released node's
    // BR_RELEASE/BR_DECREFS must reach the guest even if nothing else happens.
    drain_node_work();
    if (T.pend_len) {
        flush_pend(bwr);
        return 0;
    }
    if (T.reply_seq > 0) {
        uint32_t seq = (uint32_t)T.reply_seq;
        pthread_mutex_lock(&g.mu);
        struct slot* s = slot_for(seq);
        while (s && !s->done) pthread_cond_wait(&g.cv_rsp, &g.mu);
        if (!s) {
            pthread_mutex_unlock(&g.mu);
            WARN("reply slot for seq %u vanished", seq);
            T.reply_seq = -1;
            return 0;
        }
        struct slot done = *s;
        s->used = 0;
        s->data = NULL;
        s->offs = NULL;
        pthread_mutex_unlock(&g.mu);
        T.reply_seq = -1;
        // BR_TRANSACTION_COMPLETE was already handed out in the previous ioctl
        // (or is still pending); make sure it precedes BR_REPLY.
            pend_cmd(BR_TRANSACTION_COMPLETE);
        if (done.dead) {
            // A transaction whose target died is `BR_DEAD_REPLY`: libbinder
            // throws `DeadObjectException` instead of a generic runtime error.
            uint32_t cmd = BR_DEAD_REPLY;
            pend_append(&cmd, 4);
        } else if (done.status != 0 || done.data == NULL) {
            uint32_t cmd = BR_FAILED_REPLY;
            pend_append(&cmd, 4);
        } else if (build_reply(&done) != 0) {
            // FLAKEWIN: the reply could not be allocated (transaction buffer
            // exhausted, named by the `ART_RESOURCE_LIMIT` warning inside
            // `build_reply`). libbinder turns `BR_FAILED_REPLY` into
            // `RemoteException("Transaction failed")` on the caller's side; a
            // reply that never comes would leave the guest blocked in
            // `waitForResponse` (that is a wedged `transact`).
            uint32_t cmd = BR_FAILED_REPLY;
            pend_append(&cmd, 4);
        }
        free(done.data);
        free(done.offs);
        flush_pend(bwr);
        return 0;
    }
    // Nothing pending: wait for an incoming transaction.  A non-looper thread
    // must not park here, or a oneway transact would hang; the timeout keeps a
    // misclassification from turning into a deadlock.
    pthread_mutex_lock(&g.mu);
    if (!T.is_looper) {
        // Nothing to read and this thread is not a looper: return immediately
        // rather than parking on (and stealing) another thread's callback.
        pthread_mutex_unlock(&g.mu);
        bwr->read_consumed = 0;
        return 0;
    }
    // H4: block until an incoming transaction is queued. The old 20 ms timed
    // wait woke every looper thread 50 times/s while the guest was idle (two
    // such threads per guest) and re-checked a condition that cannot change
    // without the broadcast below. `cv_txn` is broadcast under `g.mu` whenever
    // an F_TXN frame is queued, so an untimed wait cannot miss it and adds no
    // latency; process teardown ends the thread. Non-loopers already returned
    // above and never park here.
    {
        // Back in read: the handler of this thread's last delivery returned, so
        // the queue it owned is free for the next transaction (see
        // `g_owner_held`). Without this the owner would park below still
        // holding it.
        pid_t me = (pid_t)syscall(__NR_gettid);
        if (g_queue_owner == me) {
            g_owner_held = 0;
            if (g.in_head == NULL) {
                g_queue_owner = 0;
                pthread_cond_broadcast(&g.cv_own);
            }
        }
    }
    while (g.in_head == NULL && !g_node_pending && g.death_count == 0) {
        pthread_cond_wait(&g.cv_txn, &g.mu);
    }
    // MPROC5b: death notifications are queued by `F_DEATH` on the reader thread
    // and delivered here, on the thread that dispatches callbacks. They do not
    // use a reply slot: `BR_DEAD_BINDER` carries the registered cookie.
    if (g.death_count > 0) {
        while (g.death_count > 0) {
            uint64_t cookie = g.death_queue[g.death_head];
            g.death_head = (g.death_head + 1) % E3G_MAX_DEATH;
            g.death_count--;
            uint32_t cmd = BR_DEAD_BINDER;
            pend_append(&cmd, 4);
            pend_append(&cookie, 8);
        }
        pthread_mutex_unlock(&g.mu);
        flush_pend(bwr);
        pthread_mutex_lock(&g.mu);
    }
    if (g.in_head == NULL) {
        // Only node work (or nothing) woke us: hand the release commands out
        // and park again.
        pthread_mutex_unlock(&g.mu);
        drain_node_work();
        if (T.pend_len) flush_pend(bwr);
        return 0;
    }
    // Peer-initiated transactions are delivered only to a thread that has
    // entered the binder looper.  A thread that is merely transacting must
    // never consume (and then fail to dispatch) another thread's callback.
    if (!T.is_looper) {
        pthread_mutex_unlock(&g.mu);
        bwr->read_consumed = 0;
        return 0;
    }
    // A deferred node release is retried only when nothing queued names it any
    // more; `drain_deferred_refs` re-checks each entry.
    if (g.in_head == NULL) {
        pthread_mutex_unlock(&g.mu);
        drain_deferred_refs();
        pthread_mutex_lock(&g.mu);
    }
    pid_t self_tid = (pid_t)syscall(__NR_gettid);
    if (g_queue_owner == self_tid) {
        // Back in read: the handler of the last delivery returned.
        g_owner_held = 0;
    }
    while (g_queue_owner != 0 && g_queue_owner != self_tid) {
        if (!g_owner_held) {
            // Another thread owns the queue and delivers its transactions in order.
            pthread_mutex_unlock(&g.mu);
            bwr->read_consumed = 0;
            return 0;
        }
        // The owner is still running the handler of a oneway delivery: the next
        // transaction waits for it (bounded, see `E3G_OWNER_LEASE_MS`).
        struct timespec until = g_owner_since;
        until.tv_nsec += (long)E3G_OWNER_LEASE_MS * 1000000L;
        until.tv_sec += until.tv_nsec / 1000000000L;
        until.tv_nsec %= 1000000000L;
        struct timespec now;
        clock_gettime(CLOCK_MONOTONIC, &now);
        if (now.tv_sec > until.tv_sec ||
            (now.tv_sec == until.tv_sec && now.tv_nsec >= until.tv_nsec)) {
            WARN("oneway handler on tid %d held the incoming queue for %d ms: delivering the "
                 "next transaction on tid %d",
                 (int)g_queue_owner, E3G_OWNER_LEASE_MS, (int)self_tid);
            break;
        }
        pthread_cond_timedwait(&g.cv_own, &g.mu, &until);
        if (g.in_head == NULL) {
            // The owner drained the queue while this thread waited.
            pthread_mutex_unlock(&g.mu);
            bwr->read_consumed = 0;
            return 0;
        }
    }
    g_queue_owner = self_tid;
    int delivered = -1;
    if (g.in_head != NULL) delivered = deliver_incoming();
    if (g.in_head == NULL && !g_owner_held) {
        g_queue_owner = 0;
        pthread_cond_broadcast(&g.cv_own);
    }
    pthread_mutex_unlock(&g.mu);
    // The delivery is in libbinder's hands now, so a release that was held back
    // for that node may run.
    drain_deferred_refs();
    if (delivered == 0) flush_pend(bwr);
    else bwr->read_consumed = 0;
    return 0;
}

#ifndef E3G_HOST_TEST
// --------------------------------------------------- (4) fd / ioctl interception
static const char* kBinderPaths[] = {"/dev/binder", "/dev/hwbinder", "/dev/vndbinder",
                                     "/dev/binderfs/binder", NULL};
static int g_fake_fds[8];
static int g_fake_n;

static int is_binder_path(const char* p) {
    if (p == NULL) return 0;
    for (int i = 0; kBinderPaths[i]; i++)
        if (strcmp(p, kBinderPaths[i]) == 0) return 1;
    return 0;
}

static int is_our_fd(int fd) {
    for (int i = 0; i < g_fake_n; i++)
        if (g_fake_fds[i] == fd) return 1;
    return 0;
}

static int fake_binder(const char* path) {
    int fd = (int)syscall(__NR_memfd_create, "e3g-binder", MFD_CLOEXEC);
    if (fd < 0) {
        WARN("memfd_create failed: %s", strerror(errno));
        return -1;
    }
    if (ftruncate(fd, BINDER_VM_SIZE) != 0) WARN("ftruncate failed: %s", strerror(errno));
    if (g_fake_n < 8) g_fake_fds[g_fake_n++] = fd;
    driver_init(fd);
    DBG("open(%s) -> memfd %d (driver emulated in-process)", path, fd);
    return fd;
}

typedef int (*open_fn)(const char*, int, ...);
typedef int (*openat_fn)(int, const char*, int, ...);
typedef int (*ioctl_fn)(int, unsigned long, ...);

int open(const char* path, int flags, ...) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "open");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(path, flags, mode);
}

int open64(const char* path, int flags, ...) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "open64");
    va_list ap;
    va_start(ap, flags);
    mode_t mode = (mode_t)va_arg(ap, int);
    va_end(ap);
    return real(path, flags, mode);
}

int __open_2(const char* path, int flags) {
    if (is_binder_path(path)) {
        int fd = fake_binder(path);
        if (fd >= 0) return fd;
    }
    static open_fn real;
    if (!real) real = (open_fn)dlsym(RTLD_NEXT, "__open_2");
    return real(path, flags);
}

#ifdef ACOS_DRIVER_HOST_TEST
typedef unsigned long ioctl_request_t;   // glibc: unsigned long
#else
typedef int ioctl_request_t;             // bionic: int
#endif

int ioctl(int fd, ioctl_request_t request, ...) {
    va_list ap;
    va_start(ap, request);
    void* arg = va_arg(ap, void*);
    va_end(ap);

    static ioctl_fn real;
    if (!real) real = (ioctl_fn)dlsym(RTLD_NEXT, "ioctl");

    if (is_our_fd(fd)) {
        switch ((unsigned int)request) {
            case BINDER_VERSION:
                if (arg) ((struct binder_version*)arg)->protocol_version =
                        BINDER_CURRENT_PROTOCOL_VERSION;
                return 0;
            case BINDER_SET_MAX_THREADS:
            case BINDER_ENABLE_ONEWAY_SPAM_DETECTION:
            case BINDER_THREAD_EXIT:
            case BINDER_SET_CONTEXT_MGR:
            case BINDER_SET_CONTEXT_MGR_EXT:
            case BINDER_SET_IDLE_TIMEOUT:
            case BINDER_SET_IDLE_PRIORITY:
                DBG("ioctl(0x%x) -> 0", request);
                return 0;
            case BINDER_WRITE_READ:
                return e3g_write_read((struct binder_write_read*)arg);
            default:
                WARN("ioctl(fd=%d, req=0x%x) -> ENOTTY", fd, (unsigned)request);
                errno = ENOTTY;
                return -1;
        }
    }
    return ((ioctl_fn)real)(fd, (unsigned long)request, arg);
}

// --------------------------------------------------------- (4) JNI bridge
#ifndef ACOS_DRIVER_HOST_TEST
static void mangle_android_register(const char* plain, char* out, size_t n) {
    snprintf(out, n, "_ZN7android%zu%sEP7_JNIEnv", strlen(plain), plain);
}

static void mangle_global_register(const char* plain, char* out, size_t n) {
    snprintf(out, n, "_Z%zu%sP7_JNIEnv", strlen(plain), plain);
}

static void* lookup_symbol(const char* plain, char* mangled, size_t n, int* which) {
    mangle_android_register(plain, mangled, n);
    void* p = dlsym(RTLD_DEFAULT, mangled);
    if (p) {
        *which = 1;
        return p;
    }
    char gmangled[256];
    mangle_global_register(plain, gmangled, sizeof(gmangled));
    p = dlsym(RTLD_DEFAULT, gmangled);
    if (p) {
        snprintf(mangled, n, "%s", gmangled);
        *which = 2;
        return p;
    }
    p = dlsym(RTLD_DEFAULT, plain);
    *which = 3;
    return p;
}

JNIEXPORT jint JNICALL Java_dev_acos_e3g_Nat_register(JNIEnv* env, jclass klass, jstring name) {
    (void)klass;
    const char* plain = (*env)->GetStringUTFChars(env, name, NULL);
    char mangled[256];
    int which = 0;
    void* p = lookup_symbol(plain, mangled, sizeof(mangled), &which);
    if (p == NULL) {
        WARN("register: missing symbol %s (%s)", plain, mangled);
        (*env)->ReleaseStringUTFChars(env, name, plain);
        return 0;
    }
    typedef void (*register_fn)(JNIEnv*);
    register_fn fn = (register_fn)p;
    DBG("register: %s @ %p", plain, p);
    fn(env);
    jint rc = 1;
    if ((*env)->ExceptionCheck(env)) {
        jthrowable t = (*env)->ExceptionOccurred(env);
        (*env)->ExceptionClear(env);
        (*env)->Throw(env, t);
        rc = -1;
    }
    (*env)->ReleaseStringUTFChars(env, name, plain);
    return rc;
}

#endif  // !ACOS_DRIVER_HOST_TEST (JNI bridge)

// ------------------------------------------------------- fault diagnostics
// `E3G_CRASH=1` installs a SIGSEGV/SIGBUS/SIGABRT handler that prints the fault
// address, the faulting instruction pointer, every stack word that resolves to
// a loaded module (a poor man's unwind), the /proc/self/maps line covering
// each, and the driver's node table.  This is the only way to get a native
// backtrace here: the mini-root has no tombstoned/debuggerd, and running under
// gdb changes the timing enough to hide the fault.
static void crash_print_addr(const char* tag, uintptr_t a) {
    Dl_info di;
    if (a != 0 && dladdr((void*)a, &di) != 0 && di.dli_fname != NULL) {
        dprintf(2, "  %s %p %s+0x%lx %s\n", tag, (void*)a, di.dli_fname,
                (unsigned long)(a - (uintptr_t)di.dli_fbase),
                di.dli_sname ? di.dli_sname : "?");
    } else if (a != 0) {
        dprintf(2, "  %s %p <unmapped/unknown>\n", tag, (void*)a);
    }
}

// Print the /proc/self/maps line containing [a] (one open/read, manual parse).
static void crash_print_map(uintptr_t a) {
    if (a == 0) return;
    int fd = open("/proc/self/maps", O_RDONLY | O_CLOEXEC);
    if (fd < 0) return;
    static char buf[65536];
    ssize_t n = read(fd, buf, sizeof(buf) - 1);
    close(fd);
    if (n <= 0) return;
    buf[n] = 0;
    for (char* line = buf; line < buf + n;) {
        char* eol = memchr(line, '\n', (size_t)(buf + n - line));
        if (eol == NULL) eol = buf + n;
        uintptr_t lo = 0, hi = 0;
        int field = 0;   // 0 = low half of "lo-hi", 1 = high half
        for (char* p = line; p < eol && *p != ' '; p++) {
            char c = *p;
            if (c == '-') { field = 1; continue; }
            int v;
            if (c >= '0' && c <= '9') v = c - '0';
            else if (c >= 'a' && c <= 'f') v = c - 'a' + 10;
            else if (c >= 'A' && c <= 'F') v = c - 'A' + 10;
            else continue;
            if (field == 0) lo = (lo << 4) | (uintptr_t)v;
            else hi = (hi << 4) | (uintptr_t)v;
        }
        if (a >= lo && a < hi) {
            char tmp = *eol;
            *eol = 0;
            dprintf(2, "  maps %p: %s\n", (void*)a, line);
            *eol = tmp;
        }
        line = eol + 1;
    }
}

static void crash_handler(int sig, siginfo_t* si, void* ucv) {
    uintptr_t ip = 0, sp = 0, bp = 0, rdi = 0, rsi = 0;
#if defined(__x86_64__) && !defined(ACOS_DRIVER_HOST_TEST)
    if (ucv != NULL) {
        // bionic x86_64: mcontext_t is { gregset_t gregs; ... } indexed by REG_*.
        struct ucontext* uc = (struct ucontext*)ucv;
        ip = (uintptr_t)uc->uc_mcontext.gregs[REG_RIP];
        sp = (uintptr_t)uc->uc_mcontext.gregs[REG_RSP];
        bp = (uintptr_t)uc->uc_mcontext.gregs[REG_RBP];
        rdi = (uintptr_t)uc->uc_mcontext.gregs[REG_RDI];
        rsi = (uintptr_t)uc->uc_mcontext.gregs[REG_RSI];
    }
#else
    (void)ucv;
#endif
    dprintf(2, "\n=== ACOS binder driver: fatal signal %d (code=%d) ===\n", sig,
            si ? si->si_code : -1);
    dprintf(2, "fault_addr=%p ip=%p rsp=%p rbp=%p rdi=%p rsi=%p\n",
            si ? si->si_addr : NULL, (void*)ip, (void*)sp, (void*)bp, (void*)rdi, (void*)rsi);
    crash_print_addr("ip       ", ip);
    crash_print_map((uintptr_t)(si ? si->si_addr : 0));
    crash_print_map(ip);
    crash_print_map(sp);
    if (bp != 0) crash_print_addr("frame rbp", bp);
    // Poor man's unwind: locals and arguments of every live frame sit on the
    // stack, so scan it for words that point into a loaded module.
    dprintf(2, "stack scan (module + offset, most recent first):\n");
    int shown = 0;
    if (sp != 0) {
        for (uintptr_t p = sp; p < sp + 6144 && shown < 40; p += 8) {
            uintptr_t w = 0;
            memcpy(&w, (void*)p, sizeof(w));
            Dl_info di;
            if (w != 0 && dladdr((void*)w, &di) != 0 && di.dli_fname != NULL) {
                dprintf(2, "  [rsp+%3lu] %p %s+0x%lx %s\n", (unsigned long)(p - sp), (void*)w,
                        di.dli_fname, (unsigned long)(w - (uintptr_t)di.dli_fbase),
                        di.dli_sname ? di.dli_sname : "?");
                shown++;
            }
        }
    }
    dprintf(2, "driver node table (%d):\n", g.n_nodes);
    for (int i = 0; i < g.n_nodes; i++)
        dprintf(2, "  wire=%u weakref=%p cookie=%p\n", g.nodes[i].wire,
                (void*)(uintptr_t)g.nodes[i].binder, (void*)(uintptr_t)g.nodes[i].cookie);
    dprintf(2, "  this thread: looper=%d have_reply_to=%d reply_to_seq=%u pend=%zu txn_bufs=%d\n",
            T.is_looper, T.have_reply_to, T.reply_to_seq, T.pend_len, g_n_txnbufs);
    dprintf(2, "=== end ===\n");
    _exit(70 + (sig & 15));
}

static void* __attribute__((noinline)) crash_install(void) {
    const char* on = getenv("E3G_CRASH");
    if (on == NULL || *on == 0 || *on == '0') return NULL;
    static char altstack[64 * 1024];
    stack_t ss;
    memset(&ss, 0, sizeof(ss));
    ss.ss_sp = altstack;
    ss.ss_size = sizeof(altstack);
    sigaltstack(&ss, NULL);
    struct sigaction sa;
    memset(&sa, 0, sizeof(sa));
    sa.sa_sigaction = crash_handler;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    sigaction(SIGSEGV, &sa, NULL);
    sigaction(SIGBUS, &sa, NULL);
    sigaction(SIGABRT, &sa, NULL);
    DBG("crash reporter installed");
    return NULL;
}

struct looper_arg {
    void* vm;
    pthread_mutex_t lock;
    pthread_cond_t cond;
    int state;
};

static struct looper_arg looper_state = {
    .vm = NULL,
    .lock = PTHREAD_MUTEX_INITIALIZER,
    .cond = PTHREAD_COND_INITIALIZER,
    .state = 0,
};

static void looper_finish(struct looper_arg* a, int state) {
    pthread_mutex_lock(&a->lock);
    a->state = state;
    pthread_cond_broadcast(&a->cond);
    pthread_mutex_unlock(&a->lock);
}

static int looper_wait(struct looper_arg* a) {
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_sec += 30;
    while (a->state == 0) {
        if (pthread_cond_timedwait(&a->cond, &a->lock, &deadline) == ETIMEDOUT) break;
    }
    int state = a->state;
    pthread_mutex_unlock(&a->lock);
    return state;
}

#ifndef ACOS_DRIVER_HOST_TEST
// Attach a native thread to the VM and turn it into a binder looper:
// IPCThreadState::self()->joinThreadPool(true).  This is the thread that
// receives peer-initiated BR_TRANSACTIONs (reverse calls into a Java Binder).
static void* looper_main(void* p) {
    struct looper_arg* a = p;
    JavaVM* vm = (JavaVM*)a->vm;
    JNIEnv* env = NULL;
    jint rc = (*vm)->AttachCurrentThread(vm, &env, NULL);
    if (rc != JNI_OK) {
        WARN("AttachCurrentThread failed: %d", (int)rc);
        looper_finish(a, -1);
        return NULL;
    }
    DBG("looper thread attached (env=%p)", env);
    typedef void* (*self_fn)(void);
    typedef void (*join_fn)(void*, int);
    self_fn self = (self_fn)dlsym(RTLD_DEFAULT, "_ZN7android14IPCThreadState4selfEv");
    join_fn join = (join_fn)dlsym(RTLD_DEFAULT, "_ZN7android14IPCThreadState14joinThreadPoolEb");
    if (!self || !join) {
        WARN("IPCThreadState symbols not found (self=%p join=%p)", (void*)self, (void*)join);
        looper_finish(a, -1);
        return NULL;
    }
    void* st = self();
    DBG("IPCThreadState=%p -> joinThreadPool(true)", st);
    looper_finish(a, 1);
    join(st, 1);
    WARN("joinThreadPool returned");
    return NULL;
}

// ------------------------------------------------- AndroidRuntime bootstrap
// A bare dalvikvm never ran `app_main`, so libandroid_runtime's `gCurRuntime`
// is null and `android_os_Process_setArgV0` (called by
// ActivityThread.handleBindApplication) dereferences null. Construct the real
// AndroidRuntime the way app_main does: its constructor publishes `this` into
// gCurRuntime. The slot is found from `getRuntime`'s own RIP-relative load, so
// no build offset is hardcoded.
JNIEXPORT jint JNICALL Java_dev_acos_art_LaunchMain_initAndroidRuntime(
        JNIEnv* env, jclass klass, jstring argv0) {
    (void)klass;
    void* h = dlopen("libandroid_runtime.so", RTLD_NOW | RTLD_NOLOAD);
    if (h == NULL) h = dlopen("libandroid_runtime.so", RTLD_NOW | RTLD_GLOBAL);
    if (h == NULL) {
        WARN("initAndroidRuntime: libandroid_runtime.so unavailable");
        return -1;
    }
    void* get = dlsym(h, "_ZN7android14AndroidRuntime10getRuntimeEv");
    void* ctor = dlsym(h, "_ZN7android14AndroidRuntimeC2EPcm");
    Dl_info di;
    if (get == NULL || ctor == NULL || dladdr(get, &di) == 0) {
        WARN("initAndroidRuntime: symbols missing (get=%p ctor=%p)", get, ctor);
        return -2;
    }
    typedef void* (*get_fn)(void);
    if (((get_fn)get)() != NULL) return 0;  // already initialised
    // getRuntime: 48 8b 05 <disp32>  (mov rax, [rip+disp]); slot = get+7+disp.
    const unsigned char* code = (const unsigned char*)get;
    if (code[0] != 0x48 || code[1] != 0x8b || code[2] != 0x05) {
        WARN("initAndroidRuntime: getRuntime prologue unexpected");
        return -3;
    }
    int32_t disp;
    memcpy(&disp, code + 3, sizeof(disp));
    void** slot = (void**)((char*)get + 7 + disp);
    if (*slot != NULL) return 0;
    const char* name = (*env)->GetStringUTFChars(env, argv0, NULL);
    char* a0 = strdup(name != NULL ? name : "acos");
    if (name != NULL) (*env)->ReleaseStringUTFChars(env, argv0, name);
    typedef void (*ctor_fn)(void*, char*, size_t);
    void* mem = calloc(1, 0x200);
    if (a0 == NULL || mem == NULL) return -4;
    ((ctor_fn)ctor)(mem, a0, strlen(a0));
    // Every *native callback* libandroid_runtime makes (`dispatchVsync`,
    // `NativeDisplayEventReceiver`, `~JNIObject`) goes through
    // `AndroidRuntime::getJNIEnv()`, and the image's `getJNIEnv` dereferences the
    // **static data member** `AndroidRuntime::mJavaVM`
    // (`mov GOT(mJavaVM),%rax; mov (%rax),%rdi; call *0x30(vtable)`), which
    // `AndroidRuntime::start()` is what normally sets. We construct without
    // `start()`, so it stays null and the first vsync dispatch dies at
    // `getJNIEnv+37` (Q3's crash). Publish the real VM into that symbol — not
    // into object offset 0, which is the vtable pointer the ctor just wrote.
    JavaVM* vm = NULL;
    if (mem != NULL && (*env)->GetJavaVM(env, &vm) == 0 && vm != NULL) {
        void** jvm_slot = (void**)dlsym(h, "_ZN7android14AndroidRuntime7mJavaVME");
        if (jvm_slot != NULL) {
            *jvm_slot = vm;
        } else {
            WARN("initAndroidRuntime: no AndroidRuntime::mJavaVM symbol");
        }
    }
    // `AndroidRuntime::startReg` normally installs `javaCreateThreadEtc` as the
    // `androidCreateThreadEtc` hook, which is what makes `canCallJava` threads
    // (libbinder's `binder:<pid>_<n>` pool threads) attach to the VM before
    // their entry runs. ACOS registers natives through its own allowlist and
    // never calls `startReg`, so without this hook a host transaction that
    // targets a *Java* binder (e.g. the `IResultReceiver` autofill answers after
    // tapping an `EditText`) reaches `JavaBBinder::onTransact` on an unattached
    // thread and aborts: "Binder thread started or Java binder used, but env
    // null. Attach JVM?" (W13's tap SIGABRT, W16 root cause). Install the
    // image's own thread shell after publishing `mJavaVM`, exactly as
    // `startReg` does.
    {
        typedef void (*set_create_thread_fn)(void*);
        set_create_thread_fn set_fn =
            (set_create_thread_fn)dlsym(RTLD_DEFAULT, "androidSetCreateThreadFunc");
        void* jct = dlsym(h, "_ZN7android14AndroidRuntime19javaCreateThreadEtcEPFiPvES1_PKcimPS1_");
        if (set_fn != NULL && jct != NULL) {
            set_fn(jct);
            DBG("initAndroidRuntime: installed AndroidRuntime::javaCreateThreadEtc");
        } else {
            WARN("initAndroidRuntime: cannot install the java thread shell (set=%p jct=%p)",
                 (void*)set_fn, jct);
        }
    }
    DBG("initAndroidRuntime: AndroidRuntime=%p argv0=%s slot=%p now=%p vm=%p", mem, a0,
        (void*)slot, *slot, (void*)vm);
    return *slot != NULL ? 1 : -5;
}

JNIEXPORT jint JNICALL Java_dev_acos_e3g_Nat_startBinderLooper(JNIEnv* env, jclass klass) {
    (void)klass;
    struct looper_arg* arg = &looper_state;
    JavaVM* vm = NULL;
    if ((*env)->GetJavaVM(env, &vm) != 0 || vm == NULL) {
        WARN("GetJavaVM failed");
        return -1;
    }
    pthread_mutex_lock(&arg->lock);
    arg->vm = vm;
    arg->state = 0;
    pthread_t t;
    if (pthread_create(&t, NULL, looper_main, arg) != 0) {
        pthread_mutex_unlock(&arg->lock);
        WARN("pthread_create(looper) failed");
        return -2;
    }
    pthread_detach(t);
    int state = looper_wait(arg);
    DBG("looper started=%d", state);
    return state == 1 ? 1 : 0;
}

// Peer diagnostics: number of nodes/handles and whether the socket is live.
JNIEXPORT jstring JNICALL Java_dev_acos_e3g_Nat_state(JNIEnv* env, jclass klass) {
    (void)klass;
    char buf[512];
    snprintf(buf, sizeof(buf),
             "sock=%d driver_fd=%d map=%p sizes=%zu nodes=%d handles=%d inq=%s",
             g.sock, g.fd, (void*)g.map, g.map_size, g.n_nodes, g.n_handles,
             g.in_head ? "non-empty" : "empty");
    return (*env)->NewStringUTF(env, buf);
}

// --------------------------------------------------- dev.acos.art.Nat aliases
// The shared Java-side bridge now lives under `guest/java/dev/acos/art/Nat.java`
// (the launch/session guests are not allowed to depend on another crate's test
// dex). These forward to the original entry points, so the P2f acceptance dex
// (`dev.acos.e3g.Nat`) keeps working with exactly one implementation.
JNIEXPORT jint JNICALL Java_dev_acos_art_Nat_register(JNIEnv* env, jclass klass,
                                                     jstring name) {
    return Java_dev_acos_e3g_Nat_register(env, klass, name);
}

JNIEXPORT jint JNICALL Java_dev_acos_art_Nat_startBinderLooper(JNIEnv* env, jclass klass) {
    return Java_dev_acos_e3g_Nat_startBinderLooper(env, klass);
}

JNIEXPORT jstring JNICALL Java_dev_acos_art_Nat_state(JNIEnv* env, jclass klass) {
    return Java_dev_acos_e3g_Nat_state(env, klass);
}

// ---------------------------------------------------------------- R3 crash dump
//
// Native-crash evidence for a guest that dies of a signal. bionic only installs
// a crash handler when the *linker* is built with `libdebuggerd_handler_fallback`
// (this image's `ld-android.so` links the stub: bionic/linker/Android.bp
// `liblinker_debuggerd_stub`), libc installs none, and ART only turns a fault
// into a Java exception for the faults it understands (null deref in generated
// code, stack overflow). Every other fault left ART's `FaultManager`, chained
// through libsigchain to SIG_DFL, and the process vanished with `signal 11` and
// an empty stderr — `results/render/R2.md` §2 lost a RefApp launch that way.
//
// `installCrashHandler()` appends one handler to ART's *own* signal chain
// (libsigchain, `AddSpecialSignalHandlerFn`), called after the runtime is up so
// ART's fault handlers are already in front of it: it runs only when ART
// declined the fault, so a managed NPE or a stack-overflow probe never reaches
// it. It prints one `ACOSCRASH {json}` line (signal, si_code, fault address,
// pid/tid, thread name) and then asks the runtime for the crash dump a device
// gets from debuggerd — `art::HandleUnexpectedSignalCommon(..., dump_on_stderr)`
// prints `*** *** ***`, `Fatal signal … fault addr …`, `Thread: <tid> "<name>"`,
// the registers and a `Backtrace:` of `#NN pc <hex>  <mapped library>`. Then it
// returns false: the chain continues to the previous handler and the process
// still dies of its own signal (the launcher's `GUEST_KILLED_BY_SIGNAL`).
//
// Everything here is async-signal-safe: raw `write(2)`, `gettid`, `prctl` and a
// fixed stack buffer. `ACOSART_CRASH_DUMP=0` disables the install (A/B seam).

typedef struct {
    void (*sc_sigaction)(int, siginfo_t*, void*);
    sigset_t sc_mask;
    unsigned long sc_flags;
} AcosSigchainAction;

typedef int (*AcosSigchainAddFn)(int, AcosSigchainAction*);
// void art::HandleUnexpectedSignalCommon(int, siginfo_t*, void*, bool, bool)


static volatile sig_atomic_t g_crash_installed;
static volatile sig_atomic_t g_crash_in_handler;
static char g_crash_altstack[SIGSTKSZ * 8] __attribute__((aligned(16)));

static void acos_crash_write(const char* text, size_t len) {
    ssize_t ignored = write(STDERR_FILENO, text, len);
    (void)ignored;
}

static int acos_maps_open(void) {
    return (int)syscall(__NR_openat, AT_FDCWD, "/proc/self/maps", O_RDONLY | O_CLOEXEC, 0);
}

static int acos_maps_next_line(int fd, char* line, size_t cap, char* buf, size_t buf_cap,
                               size_t* pos, size_t* len) {
    size_t out = 0;
    for (;;) {
        if (*pos >= *len) {
            ssize_t n = syscall(__NR_read, fd, buf, buf_cap);
            if (n <= 0) {
                if (out > 0) {
                    line[out] = 0;
                    return 1;
                }
                return 0;
            }
            *pos = 0;
            *len = (size_t)n;
        }
        char c = buf[(*pos)++];
        if (c == '\n') {
            line[out] = 0;
            return 1;
        }
        if (out + 1 < cap) line[out++] = c;
    }
}

static int acos_parse_hex(const char** p, unsigned long* out) {
    const char* s = *p;
    unsigned long v = 0;
    int digits = 0;
    for (;;) {
        char c = *s;
        int d;
        if (c >= '0' && c <= '9') d = c - '0';
        else if (c >= 'a' && c <= 'f') d = c - 'a' + 10;
        else if (c >= 'A' && c <= 'F') d = c - 'A' + 10;
        else break;
        v = (v << 4) | (unsigned long)d;
        s++;
        digits++;
    }
    if (!digits) return 0;
    *p = s;
    *out = v;
    return 1;
}

static int acos_maps_parse_off(const char* line, unsigned long* start, unsigned long* end,
                               char perms[5], unsigned long* file_off, const char** path) {
    const char* p = line;
    if (!acos_parse_hex(&p, start) || *p != '-') return 0;
    p++;
    if (!acos_parse_hex(&p, end)) return 0;
    while (*p == ' ') p++;
    int i = 0;
    while (i < 4 && p[i] != ' ' && p[i] != '\0') {
        perms[i] = p[i];
        i++;
    }
    perms[i] = 0;
    if (i == 0) return 0;
    p += i;
    while (*p == ' ') p++;
    unsigned long off = 0;
    if (!acos_parse_hex(&p, &off)) return 0;
    if (file_off) *file_off = off;
    for (int f = 0; f < 2; f++) {
        while (*p == ' ') p++;
        while (*p != ' ' && *p != '\0') p++;
    }
    while (*p == ' ') p++;
    *path = p;
    return 1;
}

static int acos_maps_parse(const char* line, unsigned long* start, unsigned long* end,
                           char perms[5], const char** path) {
    return acos_maps_parse_off(line, start, end, perms, NULL, path);
}

static int acos_range_mapped(unsigned long start, unsigned long len, int need_write) {
    if (len == 0) return 1;
    if (start > ~0UL - len) return 0;
    unsigned long end = start + len;
    int fd = acos_maps_open();
    if (fd < 0) return 0;
    char rbuf[1024];
    char line[512];
    size_t pos = 0, got = 0;
    unsigned long covered = start;
    int ok = 0;
    while (acos_maps_next_line(fd, line, sizeof(line), rbuf, sizeof(rbuf), &pos, &got)) {
        unsigned long ms, me;
        char perms[5];
        const char* path;
        if (!acos_maps_parse(line, &ms, &me, perms, &path)) continue;
        if (perms[0] != 'r') continue;
        if (need_write && perms[1] != 'w') continue;
        if (ms > covered) break;
        if (me > covered) {
            covered = me;
            if (covered >= end) {
                ok = 1;
                break;
            }
        }
    }
    syscall(__NR_close, fd);
    return ok;
}

static size_t acos_read_abort_message(char* out, size_t cap) {
    if (cap == 0) return 0;
    out[0] = 0;
    int fd = acos_maps_open();
    if (fd < 0) return 0;
    char rbuf[1024];
    char line[512];
    size_t pos = 0, got = 0;
    unsigned long found_start = 0, found_end = 0;
    while (acos_maps_next_line(fd, line, sizeof(line), rbuf, sizeof(rbuf), &pos, &got)) {
        unsigned long ms, me;
        char perms[5];
        const char* path;
        if (!acos_maps_parse(line, &ms, &me, perms, &path)) continue;
        if (perms[0] != 'r' || me - ms < 24) continue;
        if (strstr(path, "[anon:abort message]") != NULL) {
            found_start = ms;
            found_end = me;
            break;
        }
        if ((path[0] == '\0' || strncmp(path, "[anon:", 6) == 0) && me - ms <= 65536) {
            uint64_t m1 = 0, m2 = 0;
            memcpy(&m1, (const void*)(uintptr_t)ms, 8);
            memcpy(&m2, (const void*)(uintptr_t)(ms + 8), 8);
            if (m1 == 0xb18e40886ac388f0ULL && m2 == 0xc6dfba755a1de0b5ULL) {
                found_start = ms;
                found_end = me;
                break;
            }
        }
    }
    syscall(__NR_close, fd);
    if (found_start == 0) return 0;
    uint64_t m1 = 0, m2 = 0;
    size_t msize = 0;
    memcpy(&m1, (const void*)(uintptr_t)found_start, 8);
    memcpy(&m2, (const void*)(uintptr_t)(found_start + 8), 8);
    memcpy(&msize, (const void*)(uintptr_t)(found_start + 16), sizeof(msize));
    if (m1 != 0xb18e40886ac388f0ULL || m2 != 0xc6dfba755a1de0b5ULL) return 0;
    unsigned long map_len = found_end - found_start;
    if (msize <= 24 || map_len <= 24) return 0;
    size_t avail = map_len;
    if (msize < avail) avail = msize;
    const char* msg = (const char*)(uintptr_t)(found_start + 24);
    size_t max = avail - 24;
    if (max > cap - 1) max = cap - 1;
    size_t n = 0;
    while (n < max && msg[n] != '\0') {
        char c = msg[n];
        if (c == '\n' || c == '\r' || c == '\t') c = ' ';
        else if ((unsigned char)c < 0x20 || (unsigned char)c >= 0x7f) c = '?';
        out[n++] = c;
    }
    out[n] = 0;
    return n;
}

ssize_t process_vm_readv(pid_t pid, const struct iovec* local_iov, unsigned long liovcnt,
                         const struct iovec* remote_iov, unsigned long riovcnt,
                         unsigned long flags) {
    if (flags != 0 || pid != getpid() || local_iov == NULL || remote_iov == NULL ||
        liovcnt == 0 || riovcnt == 0) {
        errno = pid != getpid() ? EACCES : EINVAL;
        return -1;
    }
    unsigned long li = 0, ri = 0;
    size_t loff = 0, roff = 0, copied = 0;
    while (li < liovcnt && ri < riovcnt) {
        const struct iovec* l = &local_iov[li];
        const struct iovec* r = &remote_iov[ri];
        if (loff >= l->iov_len) {
            li++;
            loff = 0;
            continue;
        }
        if (roff >= r->iov_len) {
            ri++;
            roff = 0;
            continue;
        }
        size_t lrem = l->iov_len - loff;
        size_t rrem = r->iov_len - roff;
        size_t n = lrem < rrem ? lrem : rrem;
        unsigned long laddr = (unsigned long)(uintptr_t)l->iov_base + loff;
        unsigned long raddr = (unsigned long)(uintptr_t)r->iov_base + roff;
        if (!acos_range_mapped(raddr, n, 0) || !acos_range_mapped(laddr, n, 1)) {
            if (copied > 0) return (ssize_t)copied;
            errno = EFAULT;
            return -1;
        }
        memcpy((void*)(uintptr_t)laddr, (const void*)(uintptr_t)raddr, n);
        loff += n;
        roff += n;
        copied += n;
    }
    return (ssize_t)copied;
}

static int acos_fault_lib_rank(const char* path) {
    if (path == NULL || path[0] != '/') return 0;
    if (strstr(path, ".so") == NULL && strstr(path, ".apk") == NULL) return 0;
    if (strstr(path, "libartshim.so") != NULL || strstr(path, "librender_shim.so") != NULL ||
        strstr(path, "libndk_translation.so") != NULL || strstr(path, "libsigchain.so") != NULL ||
        strstr(path, "libart.so") != NULL) {
        return 0;
    }
    if (strncmp(path, "/data/", 6) == 0) return 3;
    if (strstr(path, "/arm64/") != NULL) return 2;
    return 1;
}

static int acos_find_fault_lib(void* context, char* lib_out, size_t lib_cap,
                               unsigned long* pc_out, unsigned long* off_out) {
    if (lib_out == NULL || lib_cap == 0) return 0;
    lib_out[0] = 0;
    if (pc_out) *pc_out = 0;
    if (off_out) *off_out = 0;
#if defined(__x86_64__)
    if (context == NULL) return 0;
    ucontext_t* uc = (ucontext_t*)context;
    unsigned long rip = (unsigned long)uc->uc_mcontext.gregs[REG_RIP];
    unsigned long cands[96];
    size_t ncands = 0;
    const int reg_ids[] = {
        REG_RCX, REG_RBX, REG_RDI, REG_RSI, REG_RAX, REG_RDX,
        REG_R8, REG_R9, REG_R10, REG_R11, REG_R12, REG_R13, REG_R14, REG_R15
    };
    for (size_t i = 0; i < sizeof(reg_ids) / sizeof(reg_ids[0]) && ncands < 96; i++) {
        unsigned long v = (unsigned long)uc->uc_mcontext.gregs[reg_ids[i]];
        if (v >= 0x10000UL) cands[ncands++] = v;
    }
    unsigned long rbp = (unsigned long)uc->uc_mcontext.gregs[REG_RBP];
    if (rbp >= 0x10000UL && acos_range_mapped(rbp, 512, 0)) {
        for (size_t off = 0; off < 512 && ncands < 96; off += 8) {
            unsigned long v = 0;
            memcpy(&v, (const void*)(uintptr_t)(rbp + off), sizeof(v));
            if (v >= 0x10000UL && (v & 3UL) == 0) cands[ncands++] = v;
        }
    }
    int fd = acos_maps_open();
    if (fd < 0) return 0;
    char rbuf[1024];
    char line[512];
    size_t pos = 0, got = 0;
    int best_rank = 0;
    int rip_found = 0;
    unsigned long rip_off = 0;
    char rip_lib[256] = {0};
    unsigned long best_pc = 0, best_off = 0;
    char best_lib[256] = {0};
    while (acos_maps_next_line(fd, line, sizeof(line), rbuf, sizeof(rbuf), &pos, &got)) {
        unsigned long ms, me, moff;
        char perms[5];
        const char* path;
        if (!acos_maps_parse_off(line, &ms, &me, perms, &moff, &path)) continue;
        if (perms[0] != 'r' || path[0] != '/') continue;
        int rank = acos_fault_lib_rank(path);
        if (rank == 0) continue;
        if (!rip_found && rip >= ms && rip < me) {
            rip_found = 1;
            rip_off = moff + (rip - ms);
            snprintf(rip_lib, sizeof(rip_lib), "%s", path);
        }
        if (rank > best_rank) {
            for (size_t i = 0; i < ncands; i++) {
                if (cands[i] >= ms && cands[i] < me) {
                    best_rank = rank;
                    best_pc = cands[i];
                    best_off = moff + (cands[i] - ms);
                    snprintf(best_lib, sizeof(best_lib), "%s", path);
                    break;
                }
            }
        }
    }
    syscall(__NR_close, fd);
    const char* chosen = NULL;
    unsigned long chosen_pc = 0, chosen_off = 0;
    if (rip_found) {
        chosen = rip_lib;
        chosen_pc = rip;
        chosen_off = rip_off;
    } else if (best_rank > 0) {
        chosen = best_lib;
        chosen_pc = best_pc;
        chosen_off = best_off;
    }
    if (chosen == NULL) return 0;
    size_t n = 0;
    while (chosen[n] != '\0' && n + 1 < lib_cap) {
        char c = chosen[n];
        if (c == '"' || c == '\\' || (unsigned char)c < 0x20 || (unsigned char)c >= 0x7f) c = '?';
        lib_out[n++] = c;
    }
    lib_out[n] = 0;
    if (pc_out) *pc_out = chosen_pc;
    if (off_out) *off_out = chosen_off;
    return n > 0 ? 1 : 0;
#else
    (void)context;
    return 0;
#endif
}

// The handler ART/sigchain calls for a fault ART did not claim. Returns 0
// ("not handled") so the chain continues: the process must still die of its own
// signal, and the launcher's taxonomy must not change.
static int acos_crash_handler(int sig, siginfo_t* info, void* context) {
    if (g_crash_in_handler) return 0;  // re-entered (a fault inside the dump)
    g_crash_in_handler = 1;

    char thread_name[32] = {0};
#ifdef PR_GET_NAME
    (void)prctl(PR_GET_NAME, thread_name, 0, 0, 0);
#else
    {
        // <sys/prctl.h> is not pulled in by this translation unit; the request
        // code is part of the kernel ABI, and bionic's prctl() is the syscall.
        (void)prctl(16 /* PR_GET_NAME */, thread_name, 0, 0, 0);
    }
#endif
    for (char* p = thread_name; *p; p++) {
        // JSON-safe: a thread name is kernel-adjacent, never trusted verbatim.
        if (*p == '"' || *p == '\\' || (unsigned char)*p < 0x20 ||
            (unsigned char)*p >= 0x7f) {
            *p = '?';
        }
    }
    long code = info != NULL ? info->si_code : 0;
    unsigned long addr = 0;
    if (info != NULL && (sig == SIGSEGV || sig == SIGBUS || sig == SIGILL ||
                         sig == SIGFPE || sig == SIGTRAP)) {
        addr = (unsigned long)info->si_addr;
    }
    char fault_lib[256] = {0};
    unsigned long fault_pc = 0, fault_off = 0;
    int has_lib = acos_find_fault_lib(context, fault_lib, sizeof(fault_lib), &fault_pc, &fault_off);
    char line[768];
    int n;
    if (has_lib) {
        n = snprintf(line, sizeof(line),
                     "ACOSCRASH {\"source\":\"acos-shim\",\"signal\":%d,\"code\":%ld,"
                     "\"fault_addr\":\"0x%lx\",\"fault_pc\":\"0x%lx\","
                     "\"fault_lib\":\"%s\",\"fault_offset\":\"0x%lx\","
                     "\"pid\":%ld,\"tid\":%ld,\"thread\":\"%s\"}\n",
                     sig, code, addr, fault_pc, fault_lib, fault_off,
                     (long)getpid(), (long)gettid(), thread_name);
    } else {
        n = snprintf(line, sizeof(line),
                     "ACOSCRASH {\"source\":\"acos-shim\",\"signal\":%d,\"code\":%ld,"
                     "\"fault_addr\":\"0x%lx\",\"pid\":%ld,\"tid\":%ld,"
                     "\"thread\":\"%s\"}\n",
                     sig, code, addr, (long)getpid(), (long)gettid(), thread_name);
    }
    if (n > 0) {
        acos_crash_write(line, (size_t)(n < (int)sizeof(line) ? n : (int)sizeof(line) - 1));
    }
    char abort_msg[512];
    size_t abort_len = acos_read_abort_message(abort_msg, sizeof(abort_msg));
    if (abort_len > 0) {
        char aline[544];
        int an = snprintf(aline, sizeof(aline), "ACOSABORT %s\n", abort_msg);
        if (an > 0) {
            acos_crash_write(aline,
                             (size_t)(an < (int)sizeof(aline) ? an : (int)sizeof(aline) - 1));
        }
    }

    // ART's own crash dump: the `*** *** ***`/`Fatal signal`/`Registers`/
    // `Backtrace` block a device gets from debuggerd, built by the runtime that
    // owns the maps, the unwinder and the symbol tables.
    // The runtime's own tombstone (`*** *** ***` / `Fatal signal … fault addr …`
    // / `Thread: <tid> "<name>"` / registers / `Backtrace` with mapped library
    // paths) is installed by ART itself, *before* its sigchain, and therefore
    // runs right after this handler in the chain — see
    // `crates/acos-art/src/lib.rs::android_root_for_guest` for the seam that
    // turns it on. Deliberately not called from here: the runtime's dumper
    // starts with `MutexLock mu(Thread::Current(), …)`, and a thread the runtime
    // does not know (this handler also runs for faults on native-only threads)
    // would take a second fault inside its own report.
    g_crash_in_handler = 0;
    return 0;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_Nat_installCrashHandler(JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    if (g_crash_installed) return 1;
    const char* off = getenv("ACOSART_CRASH_DUMP");
    if (off != NULL && strcmp(off, "0") == 0) return 0;

    // One alternate signal stack for the whole process: a fault on a nearly
    // exhausted thread stack must not re-fault inside the handler.
    stack_t ss;
    memset(&ss, 0, sizeof(ss));
    ss.ss_sp = g_crash_altstack;
    ss.ss_size = sizeof(g_crash_altstack);
    ss.ss_flags = 0;
    (void)sigaltstack(&ss, NULL);

    void* sigchain = dlopen("libsigchain.so", RTLD_NOW);
    if (sigchain == NULL) {
        sigchain = dlopen("/apex/com.android.art/lib64/libsigchain.so", RTLD_NOW);
    }
    if (sigchain == NULL) return -2;
    AcosSigchainAddFn add =
        (AcosSigchainAddFn)dlsym(sigchain, "AddSpecialSignalHandlerFn");
    if (add == NULL) return -3;
    AcosSigchainAction action;
    memset(&action, 0, sizeof(action));
    action.sc_sigaction = (void (*)(int, siginfo_t*, void*))acos_crash_handler;
    unsigned long flags = 0;
    action.sc_flags = flags;
    const int signals[] = {SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT};
    for (size_t i = 0; i < sizeof(signals) / sizeof(signals[0]); i++) {
        if (!add(signals[i], &action)) return -4;
    }
    g_crash_installed = 1;
    fprintf(stderr, "ACOSLAUNCH MARK crash-handler installed sigchain=%p\n", (void*)add);
    fflush(stderr);
    return 1;
}

// JNI: dev.acos.art.Nat.crashTest(int) — the deterministic fixture for the
// crash-evidence path. Reachable only from the launch guest, and only when
// `ACOSLAUNCH_CRASH_TEST` names a mode (0 = SIGSEGV on an unmapped page,
// 1 = SIGABRT). Never reachable from an APK.
// ZDEFAULT1: a zygote child drops the guest-log connection it inherited from the
// keeper, so its entries reach *its* session's `/dev/socket/logdw`. The sink state
// lives in the preload shim (`shim/artshim.c`); both are preloaded, so the symbol
// resolves from the global scope. 1 = reset, 0 = no shim in this process.
JNIEXPORT jint JNICALL Java_dev_acos_art_Nat_resetLogSink(JNIEnv* env, jclass klass) {
    (void)env;
    (void)klass;
    void (*reset)(void) = (void (*)(void))dlsym(RTLD_DEFAULT, "acosart_log_reset");
    if (reset == NULL) return 0;
    reset();
    return 1;
}

JNIEXPORT jint JNICALL Java_dev_acos_art_Nat_crashTest(JNIEnv* env, jclass klass, jint mode) {
    (void)env;
    (void)klass;
    if (mode == 1) {
        typedef void (*set_abort_fn)(const char*);
        set_abort_fn set_abort =
            (set_abort_fn)dlsym(RTLD_DEFAULT, "android_set_abort_message");
        if (set_abort != NULL) set_abort("ACOS crash test abort");
        raise(SIGABRT);
        for (;;) {
        }
    }
    volatile unsigned long* unmapped = (volatile unsigned long*)0;
    *unmapped = 0xacc0deadUL;
    return 0;
}

#endif  // !ACOS_DRIVER_HOST_TEST (JNI bridge / AndroidRuntime bootstrap)
#endif  // !E3G_HOST_TEST (property table, framework natives)
