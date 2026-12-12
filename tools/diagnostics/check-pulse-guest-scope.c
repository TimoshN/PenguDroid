/* Host libpulse-simple load regression under the ARMv7 Bionic preload.
 * Run in an isolated process; the default lookup can abort inside libpulse.
 * Point PULSE_SERVER at a private test server, never the active desktop sink.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

struct sample_spec { int format; uint32_t rate; uint8_t channels; };

int main(int argc, char **argv) {
    const int native_first = argc == 2 && !strcmp(argv[1], "--native-first");
    if (argc > 1 && !native_first) return 2;
    int flags = RTLD_NOW | RTLD_LOCAL;
    if (native_first) flags |= RTLD_DEEPBIND;
    void *lib = dlopen("libpulse-simple.so.0", flags);
    if (!lib) { fprintf(stderr, "dlopen: %s\n", dlerror()); return 3; }
    void *(*open_stream)(const char *, const char *, int, const char *, const char *,
                         const struct sample_spec *, const void *, const void *, int *) =
        dlsym(lib, "pa_simple_new");
    void (*close_stream)(void *) = dlsym(lib, "pa_simple_free");
    const char *(*error_text)(int) = dlsym(lib, "pa_strerror");
    if (!open_stream || !close_stream || !error_text) return 4;
    /* PA_SAMPLE_S16LE; PA_STREAM_PLAYBACK; no samples are written. */
    const struct sample_spec spec = {3, 48000, 2};
    int error = 0;
    void *stream = open_stream(NULL, "PenguDroid probe", 1, NULL, "native scope probe",
                               &spec, NULL, NULL, &error);
    if (stream) {
        close_stream(stream);
        puts("PulseAudio connection opened and closed");
    } else {
        printf("PulseAudio returned a normal connection error: %d (%s)\n", error, error_text(error));
    }
    dlclose(lib);
    return 0;
}
