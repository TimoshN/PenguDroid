# Text menu probe

Build with `sh fixtures/text-menu/build.sh`, setting `ANDROID_JAR`, `R8_JAR`
and (if needed) `AAPT2`, `JAVA` and `JAVAC` as for the simple-activity fixture.
Launch `fixtures/text-menu/build/TextMenuProbe.apk` in the Qt host with matching
daemon, runtime and shim binaries.

1. Hold **Penguin** in the first field for about one second, then release.
   If Android renders its toolbar, only that toolbar should be shown; tapping
   **Select All** logs `native Select All clicked`. If Android only renders
   the selection and handles, wait for the Qt fallback menu to time out.
   Drag each handle in turn and check that `native selection` changes.
2. Repeat in the second field, whose Android toolbar is explicitly disabled.
   The Qt menu should open. Tap **Cut**, then tap at the start of the field
   and use **Paste** to restore the word (or copy and paste into a native
   Aurora editor). The fallback field logs its text length and whether its
   original value was restored, not the clipboard contents.
3. Check that long presses outside both fields and ordinary drags don't open
   the Qt menu, and that touching outside the menu dismisses it.
4. Tap **Open non-focusable toolbar**. Touch its transparent padding, then
   tap **Toolbar action**. Only the button tap should reach the toolbar;
   it logs `non-focusable toolbar action clicked` and dismisses the popup.
   Reopen it and check that its first layer frame is anchored, not at `(0,0)`.
5. Tap **Test Android copy and paste**. This replaces the clipboard with a
   synthetic Unicode sample using Android's own Copy action, checks the
   clipboard description, and pastes it back. Look for `Android copy and paste
   passed` in the guest log; the test does not log the clipboard contents.
