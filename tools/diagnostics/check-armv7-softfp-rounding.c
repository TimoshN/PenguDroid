/* Check the Android softfp -> Aurora hard-float libm entry points.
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

/* Use unversioned lookup for frexp as in de-bionic'd JNI libraries.
 * Without a shim, the host treats the low word of 1.0 as a null int *. */
#define CHECK_PARTS(T, suffix) do {                                           \
    typedef T (__attribute__((pcs("aapcs"))) *split_fn)(T, int *);            \
    typedef T (__attribute__((pcs("aapcs"))) *scale_fn)(T, int);              \
    typedef T (__attribute__((pcs("aapcs"))) *modf_fn)(T, T *);               \
    split_fn split = (split_fn)dlsym(RTLD_DEFAULT, "frexp" suffix);           \
    scale_fn scale = (scale_fn)dlvsym(RTLD_DEFAULT, "ldexp" suffix, "LIBM");  \
    scale_fn shift = (scale_fn)dlvsym(RTLD_DEFAULT, "scalbn" suffix, "LIBM"); \
    modf_fn parts = (modf_fn)dlvsym(RTLD_DEFAULT, "modf" suffix, "LIBM");     \
    int exponent = -99;                                                       \
    T whole = 0;                                                              \
    if (!split || split(1, &exponent) != 0.5 || exponent != 1 ||              \
        split(-6, &exponent) != -0.75 || exponent != 3 ||                     \
        !scale || scale(-0.75, exponent) != -6 ||                             \
        !shift || shift(6, -3) != 0.75 ||                                     \
        !parts || parts(-6.25, &whole) != -0.25 || whole != -6) {             \
        fputs("Incorrect softfp decomposition: " #T "\n", stderr);            \
        return 1;                                                             \
    }                                                                         \
} while (0)

int main(void)
{
    CHECK_PARTS(double, "");
    CHECK_PARTS(float, "f");
    CHECK_PARTS(long double, "l");
    soft_lrint round_away = (soft_lrint)dlvsym(RTLD_DEFAULT, "lround", "LIBM");
    soft_llround round_long_long = (soft_llround)dlvsym(RTLD_DEFAULT, "llround", "LIBM");
    soft_lrint round_long = (soft_lrint)dlvsym(RTLD_DEFAULT, "lrint", "LIBM");
    soft_lrintf round_long_float = (soft_lrintf)dlvsym(RTLD_DEFAULT, "lrintf", "LIBM");
    typedef long long (__attribute__((pcs("aapcs"))) *soft_llroundf)(float);
    typedef float (__attribute__((pcs("aapcs"))) *soft_binary)(float, float);
    soft_lrintf away_f = (soft_lrintf)dlvsym(RTLD_DEFAULT, "lroundf", "LIBM");
    soft_llroundf away_llf = (soft_llroundf)dlvsym(RTLD_DEFAULT, "llroundf", "LIBM");
    soft_llround nearest_ll = (soft_llround)dlvsym(RTLD_DEFAULT, "llrint", "LIBM");
    soft_lrintf exponent = (soft_lrintf)dlvsym(RTLD_DEFAULT, "ilogbf", "LIBM");
    soft_binary next_f = (soft_binary)dlvsym(RTLD_DEFAULT, "nextafterf", "LIBM");
    if (!round_away || !round_long_long || !round_long || !round_long_float ||
        !away_f || !away_llf || !nearest_ll || !exponent || !next_f) {
        fputs("Missing softfp LIBM rounding symbol\n", stderr);
        return 1;
    }
    /* In addition to a WebRTC-scale bitrate, exercise both return registers. */
    if (round_away(-18.5) != -19 || round_long_long(90000.5) != 90001 ||
        round_long_long(-4294967296.5) != -4294967297LL ||
        round_long(73.75) != 74 || round_long_float(-19.75f) != -20 ||
        away_f(-18.5f) != -19 || away_llf(4294967296.0f) != 4294967296LL ||
        nearest_ll(4294967297.75) != 4294967298LL || exponent(128.0f) != 7 ||
        next_f(1.0f, 2.0f) != 0x1.000002p0f) {
        fputs("Incorrect softfp LIBM rounding result\n", stderr);
        return 1;
    }
    puts("ARMv7 softfp LIBM decomposition, scaling and rounding: OK");
    return 0;
}
