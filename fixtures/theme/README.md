# Android theme probe

Build with `ANDROID_JAR`, `R8_JAR` and `aapt2` on PATH (or set `AAPT2`). Use
`ThemeProbe.apk` as the guest of an Aurora Qt host. The fixture displays which
resource qualifier Android selected and logs both the callback and resource
configuration from its Application, Activity and View.

On the test device, save the current value of `/desktop/jolla/theme/color_scheme`.
Start the probe with `0` (DARK) or `1` (LIGHT), switch the same dconf key while it
runs, and verify that the label, colors and callbacks change without a process
restart. Restore the original key afterwards (`dconf reset` if it was unset).
