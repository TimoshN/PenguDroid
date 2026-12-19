/* Companion to aurora-cri-video-probe.c for the signed 1278 diagnostic.
 * Logs queue metadata, not media data. It delegates to the original CRI
 * queue vtable using the same slots as both supplied CRI DSOs. Only call
 * sites verified in the specific VPX plugin are labelled and logged.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <link.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/time.h>
#include <time.h>

#define PUBLIC __attribute__((visibility("default")))
#define VPX "libcri_mana_vpx.so"
#define WARE "libcri_ware_unity.so"

struct chunk { const void *data; uint32_t bytes; };
struct site {
    unsigned offset;
    int queue;
    const char *event;
    atomic_uint calls;
    atomic_uint present;
    _Atomic uint64_t last;
};
static struct site sites[] = {
    {.offset=0xd17c, .queue=0, .event="free-size"},
    {.offset=0xd2e0, .queue=0, .event="decoder-take-free"},
    {.offset=0xd468, .queue=0, .event="decoder-unget-free"},
    {.offset=0xd53c, .queue=1, .event="decoder-publish"},
    {.offset=0xd7f0, .queue=0, .event="seed-free"},
    {.offset=0xd858, .queue=1, .event="ready-size"},
    {.offset=0xd8dc, .queue=1, .event="player-peek"},
    {.offset=0xd910, .queue=1, .event="player-unpeek"},
    {.offset=0xdac8, .queue=1, .event="player-take"},
    {.offset=0xdb08, .queue=2, .event="player-hold"},
    {.offset=0xdb7c, .queue=2, .event="held-size"},
    {.offset=0xdbb0, .queue=2, .event="release-take-held"},
    {.offset=0xdc08, .queue=0, .event="release-to-free"},
};
static atomic_uint queue_logs, time_logs, audio_logs;
static _Atomic(uintptr_t) vpxbase, warehouse, ware_lo, ware_hi;
static _Atomic(void *) clock_real, tod_real;
#ifdef CRI_ATOM_PROBE
static _Atomic(void *) atom_time_real, atom_status_real, atom_player_real;
static atomic_uint atom_logs;
#endif

static const char *basename_ptr(const char *s) {
    const char *slash = strrchr(s, '/');
    return slash ? slash + 1 : s;
}

static int find_ware(struct dl_phdr_info *info, size_t size, void *arg) {
    (void)size; (void)arg;
    if (!info->dlpi_name || strcmp(basename_ptr(info->dlpi_name), WARE)) return 0;
    for (unsigned i = 0; i < info->dlpi_phnum; ++i) {
        const ElfW(Phdr) *ph = &info->dlpi_phdr[i];
        if (ph->p_type != PT_LOAD || !(ph->p_flags & PF_X)) continue;
        uintptr_t start = info->dlpi_addr + ph->p_vaddr;
        atomic_store(&warehouse, info->dlpi_addr);
        atomic_store(&ware_lo, start);
        atomic_store(&ware_hi, start + ph->p_memsz);
        return 1;
    }
    return 0;
}

void pd_cri_note_vpx(const void *real) {
    if (atomic_load(&vpxbase)) return;
    Dl_info info = {0};
    if (dladdr(real, &info) && info.dli_fname && !strcmp(basename_ptr(info.dli_fname), VPX)) {
        atomic_store(&vpxbase, (uintptr_t)info.dli_fbase);
        dl_iterate_phdr(find_ware, NULL);
        fputs("[cri-queue] active verified-vpx-sites\n", stderr);
    }
}

typedef int (*clock_fn)(clockid_t, struct timespec *);
typedef int (*tod_fn)(struct timeval *, void *);

static void *next(_Atomic(void *) *slot, const char *symbol) {
    void *p = atomic_load(slot);
    if (!p) {
        p = dlsym(RTLD_NEXT, symbol);
        if (p) atomic_store(slot, p);
    }
    return p;
}

static uint64_t stamp(void) {
    struct timespec ts;
    clock_fn get = (clock_fn)next(&clock_real, "clock_gettime");
    if (!get || get(CLOCK_MONOTONIC, &ts)) return 0;
    return (uint64_t)ts.tv_sec * 1000 + ts.tv_nsec / 1000000;
}

static uintptr_t ware_offset(const void *caller) {
    uintptr_t p = (uintptr_t)caller;
    uintptr_t hi = atomic_load(&ware_hi);
    return p < hi && p >= atomic_load(&ware_lo) ? p - atomic_load(&warehouse) : 0;
}

static void time_sample(const char *source, uintptr_t offset, int id, int64_t sec, long fraction) {
    struct cmark { uintptr_t site; uint64_t last; };
    static _Thread_local struct cmark sample[12];
    if (!offset) return;
    struct cmark *mark = &sample[(offset >> 2) % 12];
    uint64_t now = stamp();
    if (mark->site == offset && now - mark->last < 2000) return;
    *mark = (struct cmark){offset, now};
    if (atomic_fetch_add(&time_logs, 1) >= 128) return;
    fprintf(stderr,"[cri-clock] ms=%llu host=%s site=%lx clock=%d sample=%lld:%ld\n",
            (unsigned long long)now,source,(unsigned long)offset,id,(long long)sec,fraction);
}

PUBLIC int clock_gettime(clockid_t id, struct timespec *ts) {
    clock_fn real = (clock_fn)next(&clock_real, "clock_gettime");
    if (!real) { errno = ENOSYS; return -1; }
    int rc = real(id, ts);
    uintptr_t off = ware_offset(__builtin_return_address(0));
    if (!rc && off) {
        int saved = errno;
        time_sample("clock_gettime",off,id,ts->tv_sec,ts->tv_nsec);
        errno = saved;
    }
    return rc;
}

PUBLIC int gettimeofday(struct timeval *tv, void *tz) {
    tod_fn real = (tod_fn)next(&tod_real, "gettimeofday");
    if (!real) { errno = ENOSYS; return -1; }
    int rc = real(tv,tz);
    uintptr_t off = ware_offset(__builtin_return_address(0));
    if (!rc && off) {
        int saved = errno;
        time_sample("gettimeofday",off,-1,tv->tv_sec,tv->tv_usec);
        errno = saved;
    }
    return rc;
}

static struct site *get_site(const void *caller, int q) {
    uintptr_t base = atomic_load(&vpxbase);
    uintptr_t p = (uintptr_t)caller;
    if (!base) {
        // Before the first vpx_codec_decode, the adapter may seed its pool.
        for (unsigned i = 0; i < sizeof sites / sizeof sites[0]; ++i) {
            if ((p & 4095) != (sites[i].offset & 4095) || sites[i].queue != q) continue;
            pd_cri_note_vpx(caller);
            base = atomic_load(&vpxbase);
            break;
        }
    }
    if (!base || p < base + 0xd000 || p >= base + 0xe000) return NULL;
    for (unsigned i = 0; i < sizeof sites / sizeof sites[0]; ++i)
        if (p-base == sites[i].offset && sites[i].queue == q) return &sites[i];
    return NULL;
}

static void note(struct site *site, const void *owner, int value, unsigned bytes) {
    unsigned n = atomic_fetch_add(&site->calls, 1) + 1;
    unsigned hit = value > 0 ? atomic_fetch_add(&site->present, 1) + 1 : atomic_load(&site->present);
    uint64_t now = stamp(), old = atomic_load(&site->last);
    if (n > 12 && (now-old < 1000 || !atomic_compare_exchange_strong(&site->last,&old,now))) return;
    if (n <= 12) atomic_store(&site->last,now);
    if (atomic_fetch_add(&queue_logs, 1) >= 480) return;
    /* Correlate one queue instance without logging its address or entries. */
    uintptr_t object = (uintptr_t)owner;
    unsigned id = (unsigned)((object >> 4) ^ (object >> 32)) * 0x9e3779b1u;
    fprintf(stderr,"[cri-queue] ms=%llu event=%s q=%d id=%08x calls=%u hit=%u value=%d bytes=%u\n",
            (unsigned long long)now,site->event,site->queue,id,n,hit,value,bytes);
}

/* The original exports themselves only perform this vtable dispatch. */
PUBLIC void criSj_GetChunk(void *owner, int q, int amount, struct chunk *chunk) {
    struct site *site = get_site(__builtin_return_address(0),q);
    typedef void (*fn)(void *,int,int,struct chunk *);
    ((fn)(*(void ***)owner)[2])(owner,q,amount,chunk);
    if (site && chunk) {
        int saved = errno;
        note(site,owner,chunk->data!=NULL,chunk->bytes);
        errno = saved;
    }
}
PUBLIC void criSj_PutChunk(void *owner, int q, const struct chunk *chunk) {
    struct site *site = get_site(__builtin_return_address(0),q);
    typedef void (*fn)(void *,int,const struct chunk *);
    unsigned bytes = site && chunk ? chunk->bytes : 0;
    int present = site && chunk && chunk->data != NULL;
    ((fn)(*(void ***)owner)[4])(owner,q,chunk);
    if (site) { int saved=errno; note(site,owner,present,bytes); errno=saved; }
}
PUBLIC void criSj_UngetChunk(void *owner, int q, const struct chunk *chunk) {
    struct site *site = get_site(__builtin_return_address(0),q);
    typedef void (*fn)(void *,int,const struct chunk *);
    unsigned bytes = site && chunk ? chunk->bytes : 0;
    int present = site && chunk && chunk->data != NULL;
    ((fn)(*(void ***)owner)[3])(owner,q,chunk);
    if (site) { int saved=errno; note(site,owner,present,bytes); errno=saved; }
}
PUBLIC int criSj_GetTotalSize(void *owner, int q) {
    struct site *site = get_site(__builtin_return_address(0),q);
    typedef int (*fn)(void *,int);
    int bytes = ((fn)(*(void ***)owner)[5])(owner,q);
    if (site) { int saved=errno; note(site,owner,bytes/216,bytes>=0?(unsigned)bytes:0); errno=saved; }
    return bytes;
}

#ifdef CRI_ATOM_PROBE
static void *atom_next(_Atomic(void *) *slot, const char *name, const void *caller) {
    void *p = atomic_load(slot);
    if (p) return p;
    Dl_info info = {0};
    if (dladdr(caller, &info) && info.dli_fname && !strcmp(basename_ptr(info.dli_fname), WARE)) {
        void *loaded = dlopen(info.dli_fname, RTLD_NOLOAD | RTLD_NOW);
        if (loaded) p = dlsym(loaded, name);
        if (!atomic_load(&ware_hi)) dl_iterate_phdr(find_ware, NULL);
        if (p) atomic_store(slot, p);
        return p;
    }
    return dlsym(RTLD_NEXT, name);
}

static void atom_sample(unsigned op, uintptr_t offset, int64_t value) {
    static const char *const names[] = {"video-clock-ms", "playback-status", "player-status"};
    static _Thread_local uint64_t last[3];
    static _Thread_local unsigned count[3];
    if (!offset) return;
    unsigned n = ++count[op];
    uint64_t now = stamp();
    if (n > 8 && now-last[op] < 1000) return;
    last[op] = now;
    if (atomic_fetch_add(&atom_logs, 1) >= 240) return;
    fprintf(stderr,"[cri-atom] ms=%llu event=%s site=%lx calls=%u value=%lld\n",
            (unsigned long long)now,names[op],(unsigned long)offset,n,(long long)value);
}

PUBLIC int64_t criAtomExPlayback_GetTimeSyncedWithAudio(uint32_t playback_id) {
    typedef int64_t (*fn)(uint32_t);
    const void *caller = __builtin_return_address(0);
    fn real = (fn)atom_next(&atom_time_real,"criAtomExPlayback_GetTimeSyncedWithAudio",caller);
    int64_t value = real ? real(playback_id) : -1;
    int saved = errno;
    uintptr_t site = ware_offset(caller);
    /* Mana's audio-timer callback returns this milliseconds value with a
     * time unit of 1000 at return PC 0x72538 of the signed source DSO. */
    if (site == 0x72538) atom_sample(0,site,value);
    errno = saved;
    return value;
}
PUBLIC int criAtomExPlayback_GetStatus(uint32_t playback_id) {
    typedef int (*fn)(uint32_t);
    const void *caller = __builtin_return_address(0);
    fn real = (fn)atom_next(&atom_status_real,"criAtomExPlayback_GetStatus",caller);
    int value = real ? real(playback_id) : 0;
    int saved = errno;
    uintptr_t site = ware_offset(caller);
    if (site == 0x724fc) atom_sample(1,site,value);
    errno = saved;
    return value;
}
PUBLIC int criAtomExPlayer_GetStatus(void *player) {
    typedef int (*fn)(void *);
    const void *caller = __builtin_return_address(0);
    fn real = (fn)atom_next(&atom_player_real,"criAtomExPlayer_GetStatus",caller);
    int value = real ? real(player) : 0;
    int saved = errno;
    uintptr_t site = ware_offset(caller);
    if (site == 0x724e4) atom_sample(2,site,value);
    errno = saved;
    return value;
}
#endif

/* Called only from the optional shim hook. Do not modify the OpenSL result. */
PUBLIC void __pengudroid_probe_opensl_clock(unsigned op, unsigned value, unsigned state) {
    static _Thread_local unsigned calls[2];
    static _Thread_local uint64_t last[2];
    if (op > 1 || atomic_load(&audio_logs) >= 96) return;
    int saved = errno;
    uint64_t now = stamp();
    unsigned n = ++calls[op];
    if ((n <= 4 || now-last[op] >= 1000) && atomic_fetch_add(&audio_logs,1) < 96) {
        last[op] = now;
        void *stack[8];
        int count = backtrace(stack,8);
        const char *caller = "other";
        for (int i = 0; i < count; ++i) {
            if (ware_offset(stack[i])) { caller=WARE; break; }
            /* Early OpenSL calls may predate the first VPX decode. */
            Dl_info info = {0};
            if (dladdr(stack[i],&info) && info.dli_fname && !strcmp(basename_ptr(info.dli_fname),WARE)) { caller=WARE; break; }
        }
        fprintf(stderr,"[cri-opensl] ms=%llu op=%s calls=%u state=%u value=%u caller=%s\n",
                (unsigned long long)now,op?"state":"position",n,state,value,caller);
    }
    errno = saved;
}
