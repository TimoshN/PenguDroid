# Android attachment bridge

PenguDroid loads `classes.dex` in memory in the Qt-host guest process. The
provider exposes read-only `content://` URIs for copies of files selected
through the host picker. It also supplies an image-only MediaStore view of
Aurora's `Pictures` directory (subject to the host's Sailjail permission).
The provider is local to the hosted Android process, not exported to Aurora
or other apps. Declaring `Pictures` in the `.desktop` file does not grant it:
if the attachment grid is empty, check the app's saved Aurora permissions
and restart it after enabling access to pictures. MediaStore version calls
return a revision derived from the visible image paths, sizes and modification
times. The bridge has no change journal: it returns generation zero within each
revision so clients do a full read after a change instead of missing new files.

To regenerate the checked-in DEX with JDK 17 and R8 (tested with 8.5.35):

```sh
ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/r8.jar ./build.sh
```

`tests/AttachmentProviderTest.java` is a standalone ART smoke test. Compile the
class against the provider and convert just the test class with D8. Put the test
DEX and `classes.dex` in separate classpath JARs and make them read-only before
passing them to `pengudroid art-test --register-natives libandroid_runtime.so,libhwui.so`
with `--main org.pengudroid.runtime.AttachmentProviderTest`. Point
`PENGUDROID_ATTACHMENTS_FIXTURE` to a temporary directory with:

- `Pictures/sample.png` (64 × 48 pixels)
- `Pictures/hidden/.nomedia` and a copy of the PNG within `Pictures/hidden`
- `outside.png` and a symlink `Pictures/link.png` pointing to it

Leave `Unavailable` absent. The test only uses these fixtures, not the phone's
media or an installed Android app's data.
