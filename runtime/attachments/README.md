# Android attachment bridge

PenguDroid loads `classes.dex` in memory in the Qt-host guest process. The
provider exposes read-only `content://` URIs for copies of files selected
through the host picker. It also supplies an image-only MediaStore view of
Aurora's `Pictures` directory (subject to the host's Sailjail permission).
The provider is local to the hosted Android process, not exported to Aurora
or other apps.

To regenerate the checked-in DEX with JDK 17 and R8 (tested with 8.5.35):

```sh
ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/r8.jar ./build.sh
```
