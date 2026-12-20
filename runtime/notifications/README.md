# Android notification bridge

PenguDroid loads `classes.dex` before the guest's `Application.onCreate` in
Qt-host mode. The helper wraps the Android 17 `INotificationManager` instance:
local notifications are reduced to bounded text and lifecycle operations;
unrelated calls still go to the original hosted Android service. Media player
posts (`CATEGORY_TRANSPORT`) are never mirrored. Filtering happens before
any title/body is sent to Aurora. A filtered replacement withdraws the
previous notification with the same key. Cancellations and Aurora's native
call UI are unchanged.

### Per-app settings

Set these in the guest's `pengudroid.env` and restart the app. Each switch
accepts `0` or `1`. No APK, Android permission or system-wide setting changes.

| Variable | Default | Effect when enabled |
| --- | --- | --- |
| `PENGUDROID_NOTIFICATIONS_DIRECT` | 1 | Show recognized direct conversations |
| `PENGUDROID_NOTIFICATIONS_GROUPS` | 1 | Show recognized group conversations |
| `PENGUDROID_NOTIFICATIONS_CHANNELS` | 1 | Show recognized broadcast feeds |
| `PENGUDROID_NOTIFICATIONS_SUMMARIES` | 0 | Allow Android group summaries alongside individual posts |
| `PENGUDROID_NOTIFICATIONS_SERVICES` | 0 | Allow service, foreground-service and ongoing progress notifications |
| `PENGUDROID_NOTIFICATIONS_BACKLOG` | 0 | Allow messages dated before bridge startup |
| `PENGUDROID_NOTIFICATIONS_MESSAGES_ONLY` | 0 | Additionally require Android `CATEGORY_MESSAGE` |
| `PENGUDROID_NOTIFICATIONS_TRACE` | 0 | Log decisions, coarse category and importance, not text, tags or channel IDs |

For example, set `PENGUDROID_NOTIFICATIONS_CHANNELS=0` to mute known broadcast
feeds without disabling groups. Android delivery channels are not always
broadcast feeds. The bridge checks explicit chat type, known channel/group IDs
and the MessagingStyle group flag. MAX uses a shared channel for groups and
feeds: for a group without explicit chat type, the bridge infers a feed if
every sender matches the conversation title. This heuristic runs locally,
doesn't inspect message text or log names, and excludes comments. MAX's
downloaded update notice (`promo` on `ru.oneme.app.misc`) follows the service
switch. RuStore's `APP_DOWNLOADING` channel follows the same switch: download
and install progress are hidden by default, but the separate APK export receipt
is not filtered by this rule. Unclassified messages stay enabled even when individual kinds are
muted. `MESSAGES_ONLY` is stricter: some apps omit Android's category.

The newest timestamp in `android.messages` takes precedence over
`Notification.when`; an unknown/zero time is not treated as old. Apps that
repost with only the current time cannot be distinguished from fresh traffic.
The cutoff is fixed for the launch; it does not expire new messages as time
passes. Already displayed notifications from a previous launch are not cleared.

To run the JVM policy tests and regenerate the checked-in DEX:

```sh
ANDROID_JAR=/path/to/android.jar R8_JAR=/path/to/r8.jar ./build.sh
```

A device smoke test can create a `NotificationChannel`, call `notify(tag, id,
notification)` twice with different text and the same key, then call
`cancel(tag, id)` and `cancelAll()`. In Aurora's event view the entry should
update in place and then disappear. Also check a post while the running host
is in the background. `tests/NotificationFilterProbe.java` is a synthetic
`Application` entry point to exercise message, player, service, uncategorized,
secret, summary and replayed posts plus replacements and cancellations. The
last MessagingStyle update includes both history and one fresh message.
It does not use a Telegram session or real message text.
See [the Qt-host guide](../../docs/AURORA_QT_HOST.md#local-android-notifications)
for the supported subset.
