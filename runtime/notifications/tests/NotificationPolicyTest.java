package org.pengudroid.runtime;

import android.app.Notification;
import static org.pengudroid.runtime.NotificationPolicy.Kind.*;
import static org.pengudroid.runtime.NotificationPolicy.Decision.*;
import static org.pengudroid.runtime.NotificationPolicy.classify;

/** Host JVM regression tests. Android constants are inlined; no device or APK needed. */
public final class NotificationPolicyTest {
    private static final long START = 1700000000000L;
    private static final String MSG = Notification.CATEGORY_MESSAGE;

    private static NotificationPolicy policy(String... settings) {
        return new NotificationPolicy(START, false, key -> {
            for (String setting : settings) {
                String[] pair = setting.split("=");
                if (key.equals("PENGUDROID_NOTIFICATIONS_" + pair[0])) return pair[1];
            }
            return null;
        });
    }

    private static void check(Object actual, Object expected) {
        if (!expected.equals(actual)) throw new AssertionError(actual + " != " + expected);
    }

    public static void main(String[] args) {
        NotificationPolicy normal = policy();
        String store = "ru.vk.store";
        String downloads = "APP_DOWNLOADING";
        int ongoing = Notification.FLAG_ONGOING_EVENT;
        NotificationPolicy.Kind progress = classify(store, null, ongoing, downloads, null, null, null, false);
        check(normal.decide(progress, null, ongoing, 3, START), NotificationPolicy.Decision.SERVICE);
        check(classify(store, "progress", 0, downloads, null, null, null, false), NotificationPolicy.Kind.SERVICE);
        check(classify(store, null, 0, "pengudroid.apk.exports", null, null, null, false), OTHER);
        check(classify("other", null, ongoing, downloads, null, null, null, false), OTHER);
        check(policy("SERVICES=1").decide(progress, null, ongoing, 3, START), POST);
        String max = "ru.oneme.app";
        check(classify(max, MSG, 0, max + ".dialogs", null, null, null, false), DIRECT);
        check(classify(max, "promo", 0, max + ".misc", null, null, null, false), NotificationPolicy.Kind.SERVICE);
        check(classify("other", "promo", 0, max + ".misc", null, null, null, false), OTHER);
        check(classify(max, null, 0, max + ".misc", null, null, null, false), OTHER);
        check(NotificationPolicy.mayBeMaxFeed(max, GROUP, true, max + ".chats", null), true);
        check(NotificationPolicy.mayBeMaxFeed(max, GROUP, true, max + ".comments", null), false);
        check(NotificationPolicy.mayBeMaxFeed(max, GROUP, true, max + ".chats", "group"), false);
        check(NotificationPolicy.mayBeMaxFeed(max, DIRECT, false, null, null), false);
        check(NotificationPolicy.mayBeMaxFeed("other", GROUP, true, null, null), false);
        check(classify(max, MSG, 0, max + ".chats", null, "CHANNEL", true, true), CHANNEL);
        check(classify(max, MSG, 0, max + ".chats", null, null, null, true), MESSAGE);
        check(classify("other", MSG, 0, "opaque", null, null, true, true), GROUP);
        check(classify("other", MSG, 0, "opaque", null, null, false, true), DIRECT);
        check(classify("other", MSG, 0, "opaque", "channels", null, true, true), CHANNEL);
        check(classify("other", null, 0, null, null, null, null, false), OTHER);
        check(classify(max, Notification.CATEGORY_CALL, Notification.FLAG_FOREGROUND_SERVICE,
                null, null, null, null, false), OTHER);
        check(classify(max, null, Notification.FLAG_FOREGROUND_SERVICE, null, null, null, null, false),
                NotificationPolicy.Kind.SERVICE);
        check(classify(max, Notification.CATEGORY_PROGRESS, Notification.FLAG_ONGOING_EVENT,
                null, null, null, null, false), NotificationPolicy.Kind.SERVICE);
        check(classify(max, Notification.CATEGORY_PROGRESS, 0, null, null, null, null, false), OTHER);
        check(normal.decide(MESSAGE, MSG, Notification.FLAG_GROUP_SUMMARY, 3, START), SUMMARY);
        check(normal.decide(NotificationPolicy.Kind.SERVICE, "service", 0, 3, START),
                NotificationPolicy.Decision.SERVICE);
        check(normal.decide(OTHER, "transport", 0, 3, START), TRANSPORT);
        check(normal.decide(OTHER, null, 0, 3, START - 1), POST);
        check(normal.decide(DIRECT, MSG, 0, 0, START), BLOCKED);
        check(normal.decide(DIRECT, MSG, 0, 3, START - 1), BACKLOG);
        check(normal.decide(GROUP, MSG, 0, 3, START), POST);
        check(normal.decide(CHANNEL, MSG, 0, 3, START + 1), POST);
        check(normal.decide(MESSAGE, MSG, 0, 3, 0), POST);
        NotificationPolicy quiet = policy("GROUPS=0", "CHANNELS=0");
        check(quiet.decide(DIRECT, MSG, 0, 3, START), POST);
        check(quiet.decide(MESSAGE, MSG, 0, 3, START), POST);
        check(quiet.decide(GROUP, MSG, 0, 3, START), MUTED);
        check(quiet.decide(CHANNEL, MSG, 0, 3, START), MUTED);
        check(policy("DIRECT=0").decide(DIRECT, MSG, 0, 3, START), MUTED);
        check(policy("GROUPS=0").decide(CHANNEL, MSG, 0, 3, START), POST);
        check(policy("CHANNELS=0").decide(GROUP, MSG, 0, 3, START), POST);
        check(policy("CHANNELS=bad-value").decide(CHANNEL, MSG, 0, 3, START), POST);
        NotificationPolicy allow = policy("SUMMARIES=1", "SERVICES=1", "BACKLOG=1");
        check(allow.decide(MESSAGE, MSG, Notification.FLAG_GROUP_SUMMARY, 3, START - 1), POST);
        check(allow.decide(NotificationPolicy.Kind.SERVICE, "service", 0, 3, START), POST);
        check(allow.decide(OTHER, "transport", 0, 3, START), TRANSPORT);
        NotificationPolicy strict = new NotificationPolicy(START, true, key -> null);
        check(strict.decide(OTHER, null, 0, 3, START), NON_MESSAGE);
        check(strict.decide(DIRECT, MSG, 0, 3, START), POST);
        check(NotificationPolicy.categoryName("arbitrary-user-data"), "other");
        System.out.println("NotificationPolicy: passed");
    }
}
