package org.pengudroid.runtime;

import android.app.Notification;
import java.util.Locale;
import java.util.function.Function;

/** Only delivery metadata reaches the policy; no message text is matched or logged. */
final class NotificationPolicy {
    enum Kind { DIRECT, GROUP, CHANNEL, MESSAGE, SERVICE, OTHER }
    enum Decision { POST, TRANSPORT, SUMMARY, SERVICE, NON_MESSAGE, MUTED, BACKLOG, BLOCKED }

    private final long startedAt;
    private final boolean messagesOnly, direct, groups, channels, summaries, services, backlog;
    final boolean trace;

    NotificationPolicy(long startedAt, boolean messagesOnly, Function<String, String> env) {
        this.startedAt = startedAt;
        this.messagesOnly = messagesOnly;
        direct = enabled(env, "DIRECT", true);
        groups = enabled(env, "GROUPS", true);
        channels = enabled(env, "CHANNELS", true);
        summaries = enabled(env, "SUMMARIES", false);
        services = enabled(env, "SERVICES", false);
        backlog = enabled(env, "BACKLOG", false);
        trace = enabled(env, "TRACE", false);
    }

    private static boolean enabled(Function<String, String> env, String name, boolean fallback) {
        String value = env.apply("PENGUDROID_NOTIFICATIONS_" + name);
        return fallback ? !"0".equals(value) : "1".equals(value);
    }

    // Android notification channels are delivery settings, not necessarily
    // broadcast feeds. Only use unambiguous ids or explicit conversation data.
    private static Kind conversation(String value) {
        if (value == null || value.length() > 64) return null;
        switch (value.toLowerCase(Locale.ROOT)) {
            case "dialog": case "dialogs": case "private": case "direct": case "dm":
            case "personal": case "private_chats": case "direct_messages": return Kind.DIRECT;
            case "group": case "groups": case "group_chat": case "group_chats": return Kind.GROUP;
            case "channel": case "channels": case "broadcast": case "broadcasts": return Kind.CHANNEL;
            default: return null;
        }
    }

    static Kind classify(String pkg, String category, int flags, String channel, String channelGroup,
                         String chatType, Boolean isGroup, boolean hasMessages) {
        // Foreground calls are not background housekeeping.
        if (Notification.CATEGORY_CALL.equals(category) || Notification.CATEGORY_MISSED_CALL.equals(category))
            return Kind.OTHER;
        // RuStore posts download/install progress on this channel even when
        // CATEGORY_PROGRESS is absent. The APK export receipt is separate.
        if ("ru.vk.store".equals(pkg) && "APP_DOWNLOADING".equals(channel)) return Kind.SERVICE;
        // MAX 26.41 uses promo on its miscellaneous channel for the
        // downloaded-update notice. Other apps' promos are unrelated.
        if ("ru.oneme.app".equals(pkg) && "ru.oneme.app.misc".equals(channel)
                && Notification.CATEGORY_PROMO.equals(category)) return Kind.SERVICE;
        if (Notification.CATEGORY_SERVICE.equals(category)
                || (flags & Notification.FLAG_FOREGROUND_SERVICE) != 0
                || (Notification.CATEGORY_PROGRESS.equals(category)
                    && (flags & Notification.FLAG_ONGOING_EVENT) != 0)) return Kind.SERVICE;
        Kind explicit = conversation(chatType);
        if (explicit != null) return explicit;
        if ("ru.oneme.app".equals(pkg)) {
            if ("ru.oneme.app.dialogs".equals(channel)) return Kind.DIRECT;
            if ("ru.oneme.app.comments".equals(channel)) return Kind.GROUP;
            if ("ru.oneme.app.channels".equals(channel)) return Kind.CHANNEL;
        }
        Kind byId = conversation(channel);
        if (byId != null) return byId;
        Kind byGroup = conversation(channelGroup);
        if (byGroup != null) return byGroup;
        if (isGroup != null) return isGroup ? Kind.GROUP : Kind.DIRECT;
        if (hasMessages || Notification.CATEGORY_MESSAGE.equals(category)
                || ("ru.oneme.app".equals(pkg) && "ru.oneme.app.chats".equals(channel)))
            return Kind.MESSAGE;
        return Kind.OTHER;
    }

    // MAX shares the chats channel between groups and feeds. A feed's
    // MessagingStyle attributes every post to the conversation itself.
    static boolean mayBeMaxFeed(String pkg, Kind kind, Boolean isGroup, String channel, String chatType) {
        return kind == Kind.GROUP && Boolean.TRUE.equals(isGroup) && "ru.oneme.app".equals(pkg)
                && chatType == null && !"ru.oneme.app.comments".equals(channel);
    }

    // Never log arbitrary category names or custom channel ids.
    static String categoryName(String category) {
        if (category == null) return "none";
        switch (category) {
            case Notification.CATEGORY_MESSAGE: case Notification.CATEGORY_CALL:
            case Notification.CATEGORY_MISSED_CALL: case Notification.CATEGORY_SERVICE:
            case Notification.CATEGORY_TRANSPORT: case Notification.CATEGORY_STATUS:
            case Notification.CATEGORY_SOCIAL: case Notification.CATEGORY_PROGRESS:
            case Notification.CATEGORY_PROMO:
                return category;
            default: return "other";
        }
    }

    Decision decide(Kind kind, String category, int flags, int importance, long eventTime) {
        if (importance == 0) return Decision.BLOCKED;
        if (Notification.CATEGORY_TRANSPORT.equals(category)) return Decision.TRANSPORT;
        if (!summaries && (flags & Notification.FLAG_GROUP_SUMMARY) != 0) return Decision.SUMMARY;
        if (messagesOnly && !Notification.CATEGORY_MESSAGE.equals(category)) return Decision.NON_MESSAGE;
        if (kind == Kind.SERVICE && !services) return Decision.SERVICE;
        if ((kind == Kind.DIRECT && !direct) || (kind == Kind.GROUP && !groups)
                || (kind == Kind.CHANNEL && !channels)) return Decision.MUTED;
        // A fixed launch boundary, not a moving age limit: slow delivery of a
        // new message must not turn it into backlog. Zero means no timestamp.
        if (!backlog && kind != Kind.OTHER && kind != Kind.SERVICE
                && eventTime > 0 && eventTime < startedAt) return Decision.BACKLOG;
        return Decision.POST;
    }
}
