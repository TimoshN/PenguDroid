/* AAudio callback timing test. Run only with the synthetic PulseAudio sink in
 * slow-pulse.c. A normal pa_simple_write may block for several audio bursts. */
#define _POSIX_C_SOURCE 200809L
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <time.h>

typedef int32_t (*callback_t)(void *, void *, void *, int32_t);
extern int32_t AAudio_createStreamBuilder(void **);
extern void AAudioStreamBuilder_setDataCallback(void *, callback_t, void *);
extern void AAudioStreamBuilder_setFramesPerDataCallback(void *, int32_t);
extern int32_t AAudioStreamBuilder_openStream(void *, void **);
extern int32_t AAudioStreamBuilder_delete(void *);
extern int32_t AAudioStream_requestStart(void *);
extern int32_t AAudioStream_requestStop(void *);
extern int32_t AAudioStream_close(void *);
extern int32_t AAudioStream_getXRunCount(void *);
extern unsigned fixture_writes(void);

#define N 161
static int64_t ticks[N];
static atomic_int count;
static int32_t fill(void *stream, void *user, void *pcm, int32_t frames) {
    (void)stream; (void)user; (void)pcm;
    int i = atomic_load(&count);
    if (i >= N || frames != 480) return 1;
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    ticks[i] = now.tv_sec * INT64_C(1000000000) + now.tv_nsec;
    atomic_store(&count, i + 1);
    return i == N-1;
}
int main(void) {
    void *builder = NULL, *stream = NULL;
    if (AAudio_createStreamBuilder(&builder)) return 1;
    AAudioStreamBuilder_setFramesPerDataCallback(builder, 480);
    AAudioStreamBuilder_setDataCallback(builder, fill, NULL);
    if (AAudioStreamBuilder_openStream(builder, &stream)) return 2;
    AAudioStreamBuilder_delete(builder);
    if (AAudioStream_requestStart(stream)) return 3;
    struct timespec poll = {0, 10000000};
    for (int i=0; i<500 && atomic_load(&count)<N; ++i) nanosleep(&poll, NULL);
    if (AAudioStream_requestStop(stream)) return 4;
    int xruns = AAudioStream_getXRunCount(stream);
    if (AAudioStream_close(stream) || atomic_load(&count)!=N) return 5;
    unsigned fast=0, slow=0;
    int64_t max=0;
    for (int i=1; i<N; ++i) {
        int64_t d=ticks[i]-ticks[i-1];
        fast += d<3000000;
        slow += d>30000000;
        if (d>max) max=d;
    }
    double elapsed=(ticks[N-1]-ticks[0])/1e6;
    unsigned writes=fixture_writes();
    printf("AAudio: callbacks=%d writes=%u elapsed_ms=%.1f max_gap_ms=%.1f under_3ms=%u over_30ms=%u xruns=%d\n",N,writes,elapsed,max/1e6,fast,slow,xruns);
    return elapsed<1500 || elapsed>1750 || writes<N-14 || slow>3 || fast>10 || xruns;
}
