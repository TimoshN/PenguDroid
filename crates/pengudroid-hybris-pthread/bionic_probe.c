/* Test-only DSO: every pthread symbol is intentionally external. Loading it
 * after the Bionic preload verifies symbol interposition, rather than merely
 * proving that the preload constructor ran. */
#include <stdint.h>

extern int pthread_key_create(uint32_t *, void (*)(void *));
extern int pthread_key_delete(uint32_t);
extern void *pthread_getspecific(uint32_t);
extern int pthread_setspecific(uint32_t, void *);

int __pengudroid_hybris_bionic_probe(void) {
    uint32_t key = UINT32_MAX;
    int value = 0;
    int rc = pthread_key_create(&key, (void (*)(void *))0);
    if (rc != 0) return 10;
    if (pthread_getspecific(key) != 0) return 11;
    rc = pthread_setspecific(key, &value);
    if (rc != 0) return 12;
    if (pthread_getspecific(key) != &value) return 13;
    if (pthread_key_delete(key) != 0) return 14;
    return 0;
}
