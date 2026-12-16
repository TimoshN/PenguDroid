# Mouse wheel probe

Build with `ANDROID_JAR`, `R8_JAR`, Java 17 and aapt2 (`./build.sh`).
Launch `build/WheelProbe.apk` in the Qt host. No permissions required.

- Without clicking, scroll over the list on the left. One down notch should
  produce one `WheelProbe: left mouse=true` log with `v=-1.0` and an increase
  in `scrollY`. Scrolling up reverses it. A horizontal wheel sets `h`.
- Wheel over the right quarter to open a dialog, then scroll its list.
  Only `dialog` should log, with dialog-local coordinates. The list underneath
  must not move. Repeat after changing displays.
- Move the activity from the tablet to a monitor and back. Expect one
  configuration callback for each settled change. Once the new activity
  frame is visible, compare the press/release coordinates with the Qt item
  log. For example, going from 2000×1200 to 2560×1344 must keep (491, 1300)
  at (491, 1300), not scale it down to (384, 1161).
