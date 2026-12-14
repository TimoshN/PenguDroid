# Android notification bridge

PenguDroid loads `classes.dex` before the guest's `Application.onCreate` in
Qt-host mode. The helper wraps the Android 17 `INotificationManager` instance:
local notifications are reduced to bounded text and lifecycle operations;
unrelated calls still go to the original hosted Android service. Media player
posts (`CATEGORY_TRANSPORT`) are not mirrored for any hosted app. Set
`PENGUDROID_NOTIFICATIONS_MESSAGES_ONLY=1` in a guest's `pengudroid.env`
to also suppress service and other non-message posts. Cancellations and
Aurora's native call UI are unchanged.

To regenerate the checked-in DEX after modifying the Java source:

```sh
ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/r8.jar ./build.sh
```

A device smoke test can create a `NotificationChannel`, call `notify(tag, id,
notification)` twice with different text and the same key, then call
`cancel(tag, id)` and `cancelAll()`. In Aurora's event view the entry should
update in place and then disappear. Also check a post while the running host
is in the background. `tests/NotificationFilterProbe.java` is a synthetic
`Application` entry point to exercise message, player, service, uncategorized,
and secret posts plus replacements and cancellations with the filter on and
off. It does not use a Telegram session or real message text.
See [the Qt-host guide](../../docs/AURORA_QT_HOST.md#local-android-notifications)
for the supported subset.
