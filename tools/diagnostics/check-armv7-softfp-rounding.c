/* Check the Android softfp -> Aurora hard-float rounding entry points.
 * arm-linux-gnueabihf-gcc -O2 check-armv7-softfp-rounding.c -o check-rounding \
 *   -Wl,--no-as-needed -lm -ldl
 * qemu-arm-static -L /usr/arm-linux-gnueabihf \
 *   -E LD_PRELOAD=/absolute/path/libpengudroid_shim.so ./check-rounding
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>

#if !defined(__arm__) || !defined(__ARM_PCS_VFP)
#error Use the ARMv7 hard-float compiler
#endif

typedef long long (__attribute__((pcs("aapcs"))) *soft_llround)(double);
typedef long (__attribute__((pcs("aapcs"))) *soft_lrint)(double);
typedef long (__attribute__((pcs("aapcs"))) *soft_lrintf)(float);

int main(void)
{
    soft_llround round_long_long = (soft_llround)dlvsym(RTLD_DEFAULT, "llround", "LIBM");
    soft_lrint round_long = (soft_lrint)dlvsym(RTLD_DEFAULT, "lrint", "LIBM");
    soft_lrintf round_long_float = (soft_lrintf)dlvsym(RTLD_DEFAULT, "lrintf", "LIBM");
    if (!round_long_long || !round_long || !round_long_float) {
        fputs("Missing softfp LIBM rounding symbol\n", stderr);
        return 1;
    }
    /* In addition to a WebRTC-scale bitrate, exercise both return registers. */
    if (round_long_long(90000.5) != 90001 ||
        round_long_long(-4294967296.5) != -4294967297LL ||
        round_long(73.75) != 74 || round_long_float(-19.75f) != -20) {
        fputs("Incorrect softfp LIBM rounding result\n", stderr);
        return 1;
    }
    puts("ARMv7 softfp LIBM rounding: OK");
    return 0;
}
