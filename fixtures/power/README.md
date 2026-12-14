# Android power probe

Build with `ANDROID_JAR`, `R8_JAR` and `aapt2` on PATH (or set `AAPT2`), then host
`PowerProbe.apk` in the Aurora Qt host. The fixture needs no network. Use MCE's
`get_display_blanking_pause` on the system bus to check the display requests.
On Dialog-S, `/sys/kernel/debug/wakeup_sources` also reports an
`mce_cpu_keepalive` entry for the Qt host (a nonzero `active_since` means
the CPU inhibitor is active).

1. Acquire the first lock twice and the second lock once. Release the first
   twice; the CPU inhibitor must remain active until the second is released.
2. Acquire the timed lock. It must drop the CPU inhibitor after five seconds.
   The CPU inhibitor should not force the screen on. Killing the guest while
   it holds a lock must clear the inhibitor.
3. Enable and clear the window flag. Repeat with the View button and a
   separately flagged dialog. Keep-on must end when the dialog is dismissed
   (Escape also works), the host is backgrounded, or the guest dies. Returning to the host must
   restore the request if the visible guest window still has the flag.
