/* Stateless entropy for the private Android 17 compiler on pre-4.14 kernels.
 * Bionic getentropy fills the entire request or fails, retrying interruptions.
 * There is no userspace RNG state to duplicate across fork. */
typedef __SIZE_TYPE__ size_t;
extern int getentropy(void *, size_t);
extern void abort(void) __attribute__((noreturn));

__attribute__((section(".entropy_buf"), noinline))
void arc4random_buf(void *buffer, size_t length)
{
    unsigned char *p = buffer;
    while (length) {
        size_t chunk = length > 256 ? 256 : length;
        if (getentropy(p, chunk) != 0)
            abort();
        p += chunk;
        length -= chunk;
    }
}

__attribute__((section(".entropy_word")))
unsigned int arc4random(void)
{
    unsigned int word;
    arc4random_buf(&word, sizeof(word));
    return word;
}
