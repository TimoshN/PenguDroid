/*
 * Minimal OpenSL ES "buffer queue player" smoke test.
 *
 * The call sequence and structures below are the ordinary Android playback
 * path, compiled against the canonical Khronos/AOSP headers. It enqueues
 * silence only, so running it is inaudible.
 */

/*
 * OpenSLES_Platform.h spells deprecation as Clang's
 * `availability(android, ...)`. GCC does not know that attribute, so hide it;
 * the headers themselves stay unmodified.
 */
#ifndef __clang__
#define SL_API_DEPRECATED(level)
#endif

#include <SLES/OpenSLES.h>
#include <SLES/OpenSLES_Android.h>

#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <unistd.h>

#ifdef SLOW_REFILL
#include <time.h>
static uint8_t g_silence[1920]; /* 10 ms of stereo S16LE at 48 kHz */
#define MIN_CALLBACKS 100
#else
static uint8_t g_silence[4096];
#define MIN_CALLBACKS 4
#endif
static atomic_int g_callbacks;

#ifdef STANDARD_QUEUE
#define QUEUE_ITF SLBufferQueueItf
#define QUEUE_STATE SLBufferQueueState
#define QUEUE_LOCATOR SLDataLocator_BufferQueue
#define QUEUE_TYPE SL_DATALOCATOR_BUFFERQUEUE
#define QUEUE_ID SL_IID_BUFFERQUEUE
#define QUEUE_INDEX(s) (s).playIndex
#else
#define QUEUE_ITF SLAndroidSimpleBufferQueueItf
#define QUEUE_STATE SLAndroidSimpleBufferQueueState
#define QUEUE_LOCATOR SLDataLocator_AndroidSimpleBufferQueue
#define QUEUE_TYPE SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE
#define QUEUE_ID SL_IID_ANDROIDSIMPLEBUFFERQUEUE
#define QUEUE_INDEX(s) (s).index
#endif
static QUEUE_ITF g_bq;

static void bq_callback(QUEUE_ITF bq, void *context)
{
    (void)context;
    g_callbacks++;
#ifdef SLOW_REFILL
    usleep(2000); /* simulate the game's PCM mixing work */
#endif
    /* Re-enqueue the same silent buffer so playback keeps advancing. */
    (void)(*bq)->Enqueue(bq, g_silence, (SLuint32)sizeof(g_silence));
}

#define CHECK(expr)                                                           \
    do {                                                                      \
        SLresult r_ = (expr);                                                 \
        if (r_ != SL_RESULT_SUCCESS) {                                        \
            fprintf(stderr, "opensl: %s failed: %u\n", #expr, (unsigned)r_);  \
            return 1;                                                         \
        }                                                                     \
    } while (0)

int main(void)
{
    SLObjectItf engine = NULL;
    SLEngineItf engine_itf = NULL;
    SLObjectItf mix = NULL;
    SLObjectItf player = NULL;
    SLPlayItf play = NULL;

    CHECK(slCreateEngine(&engine, 0, NULL, 0, NULL, NULL));
    CHECK((*engine)->Realize(engine, SL_BOOLEAN_FALSE));
    CHECK((*engine)->GetInterface(engine, SL_IID_ENGINE, &engine_itf));

    /* No interfaces are mandatory at creation time; we fetch them below. */
    CHECK((*engine_itf)->CreateOutputMix(engine_itf, &mix, 0, NULL, NULL));
    CHECK((*mix)->Realize(mix, SL_BOOLEAN_FALSE));

    QUEUE_LOCATOR loc_bq = {
        QUEUE_TYPE,
        2
    };
    SLDataFormat_PCM format_pcm = {
        SL_DATAFORMAT_PCM,
        2,                          /* stereo */
        SL_SAMPLINGRATE_48,         /* milliHertz: 48000000 */
        SL_PCMSAMPLEFORMAT_FIXED_16,
        SL_PCMSAMPLEFORMAT_FIXED_16,
        SL_SPEAKER_FRONT_LEFT | SL_SPEAKER_FRONT_RIGHT,
        SL_BYTEORDER_LITTLEENDIAN
    };
    SLDataSource source = { &loc_bq, &format_pcm };

    SLDataLocator_OutputMix loc_outmix = { SL_DATALOCATOR_OUTPUTMIX, mix };
    SLDataSink sink = { &loc_outmix, NULL };

    CHECK((*engine_itf)->CreateAudioPlayer(engine_itf, &player, &source, &sink,
                                           0, NULL, NULL));
    CHECK((*player)->Realize(player, SL_BOOLEAN_FALSE));
    CHECK((*player)->GetInterface(player, SL_IID_PLAY, &play));
    SLVolumeItf volume = NULL;
    CHECK((*player)->GetInterface(player, SL_IID_VOLUME, &volume));
    SLmillibel level = 0;
    CHECK((*volume)->SetVolumeLevel(volume, -600));
    CHECK((*volume)->GetVolumeLevel(volume, &level));
    if (level != -600) return 2;
    CHECK((*player)->GetInterface(player, QUEUE_ID, &g_bq));

    CHECK((*g_bq)->RegisterCallback(g_bq, bq_callback, NULL));
    CHECK((*g_bq)->Enqueue(g_bq, g_silence, (SLuint32)sizeof(g_silence)));

    /* No synchronous callback while stopped; CRI refills on completion. */
    if (atomic_load(&g_callbacks) != 0) return 3;
#ifdef SLOW_REFILL
    struct timespec begin, end;
    clock_gettime(CLOCK_MONOTONIC, &begin);
#endif
    CHECK((*play)->SetPlayState(play, SL_PLAYSTATE_PLAYING));

    SLuint32 state = SL_PLAYSTATE_STOPPED;
    CHECK((*play)->GetPlayState(play, &state));
    int playing = (state == SL_PLAYSTATE_PLAYING);

    for (int i = 0; i < 200 && atomic_load(&g_callbacks) < MIN_CALLBACKS; ++i)
        usleep(10000);
#ifdef SLOW_REFILL
    clock_gettime(CLOCK_MONOTONIC, &end);
#endif
    SLmillisecond position = 0;
    CHECK((*play)->GetPosition(play, &position));
    QUEUE_STATE bq_state;
    CHECK((*g_bq)->GetState(g_bq, &bq_state));

    CHECK((*play)->SetPlayState(play, SL_PLAYSTATE_STOPPED));

    printf("opensl: engine realized, player %s, %d callbacks\n",
           playing ? "PLAYING" : "NOT PLAYING", g_callbacks);
    printf("opensl: queue count=%u index=%u position=%u\n",
           (unsigned)bq_state.count, (unsigned)QUEUE_INDEX(bq_state), (unsigned)position);

    (*player)->Destroy(player);
    (*mix)->Destroy(mix);
    (*engine)->Destroy(engine);

#ifdef SLOW_REFILL
    double elapsed = (end.tv_sec - begin.tv_sec)*1000. + (end.tv_nsec - begin.tv_nsec)/1e6;
    printf("OpenSL: elapsed_ms=%.1f playback_ms=%u\n", elapsed, (unsigned)position);
    if (elapsed > position + 80. || elapsed + 20. < position) return 4;
#endif
    return playing && atomic_load(&g_callbacks) >= MIN_CALLBACKS && position >= 80
           && QUEUE_INDEX(bq_state) >= MIN_CALLBACKS && bq_state.count <= 1 ? 0 : 1;
}
