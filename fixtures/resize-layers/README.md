# Resized Android layers

Build with Java 17, `ANDROID_JAR`, `R8_JAR` and aapt2 (`./build.sh`). Launch
`build/ResizeLayers.apk` in the tablet Qt host with orientation All. No
permissions or user data are needed.

Move between 2000×1200 and 2560×1344 and back. The normal, hardware and
software tiles keep the same bounds; all three must redraw with the new
display width, as must the background. The red strip belongs at the right
edge only. Check `ResizeLayers` draw logs and the middle row of each frame:

| Width | x=190, 550, 900, 1300, 1740 | x=1960 |
| --- | --- | --- |
| 2000 | #009944 | #cc1133 |
| 2560 | #1155cc | #1155cc |

A green software tile (x=900) on blue means the previous bitmap survived
the output change. The activity deliberately does not invalidate children
itself.
