# Text menu probe

Build with `sh fixtures/text-menu/build.sh`, setting `ANDROID_JAR`, `R8_JAR`
and (if needed) `AAPT2`, `JAVA` and `JAVAC` as for the simple-activity fixture.
Launch `fixtures/text-menu/build/TextMenuProbe.apk` in the Qt host with matching
daemon, runtime and shim binaries.

1. Hold the word **Penguin** in the first field for about one second, then
   release. If the Android toolbar is rendered, only it should be shown.
   If Android only renders the selection/handles, the Qt menu should appear.
2. Repeat in the second field, whose Android toolbar is explicitly disabled.
   The Qt menu should open. Tap **Cut**, then tap at the start of the field
   and use **Paste** to restore the word (or copy and paste into a native
   Aurora editor). The fallback field logs its text length and whether its
   original value was restored, not the clipboard contents.
3. Check that long presses outside both fields and ordinary drags don't open
   the Qt menu, and that touching outside the menu dismisses it.
