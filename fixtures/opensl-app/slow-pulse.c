/* Test-only libpulse-simple stand-in. No access to audio devices or samples. */
#define _POSIX_C_SOURCE 200809L
#include <stdatomic.h>
#include <stddef.h>
#include <time.h>
static atomic_uint writes;
unsigned fixture_writes(void) { return atomic_load(&writes); }
void *pa_simple_new(const char *server, const char *name,int direction,const char *device,
                    const char *label,const void *spec,const void *map,const void *attr,int *error) {
    (void)server; (void)name; (void)direction; (void)device; (void)label;
    (void)spec; (void)map; (void)attr; (void)error;
    return &writes;
}
int pa_simple_write(void *stream,const void *data,size_t bytes,int *error) {
    (void)stream; (void)data; (void)bytes; (void)error;
    if (atomic_fetch_add(&writes,1)%8==7) {
        struct timespec delay={0,80000000};
        nanosleep(&delay,NULL);
    }
    return 0;
}
int pa_simple_drain(void *stream,int *error) { (void)stream; (void)error; return 0; }
void pa_simple_free(void *stream) { (void)stream; }
const char *pa_strerror(int code) { (void)code; return "fixture"; }
