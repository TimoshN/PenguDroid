package org.pengudroid.runtime;

import android.app.Notification;
import android.app.NotificationManager;
import android.os.Bundle;
import android.os.Parcel;
import android.os.Parcelable;
import java.lang.reflect.Constructor;
import java.lang.reflect.Field;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** Local part of API-37 NotificationManager. Aurora owns its UI and permission. */
public final class NotificationBridge implements InvocationHandler {
    private static final int POST = 0, CANCEL = 1, CANCEL_ALL = 2;
    private static final int PRIVATE = 0, PUBLIC = 1, SECRET = 2;
    private static final int MAX_CHANNELS = 128;

    private static native void send(int op, int id, String tag, String title, String body,
                                    int visibility, boolean silent);

    private final String appPackage;
    private final NotificationPolicy policy;
    private final Object original;
    private final Field extras = Notification.class.getField("extras");
    private final Field visibility = Notification.class.getField("visibility");
    private final Method notificationChannel = Notification.class.getMethod("getChannelId");
    private final Class<?> channelType = Class.forName("android.app.NotificationChannel");
    private final Method channelId = channelType.getMethod("getId");
    private final Method importance = channelType.getMethod("getImportance");
    private final Method channelGroup = channelType.getMethod("getGroup");
    private final Parcelable.Creator<?> channelCreator =
            (Parcelable.Creator<?>) channelType.getField("CREATOR").get(null);
    private final Class<?> slice = Class.forName("android.content.pm.ParceledListSlice");
    private final Constructor<?> newSlice = slice.getConstructor(List.class);
    private final Method sliceList = slice.getMethod("getList");
    private final Map<String, Parcelable> channels = new LinkedHashMap<>();

    private NotificationBridge(String appPackage, boolean messagesOnly, Object original)
            throws ReflectiveOperationException {
        this.appPackage = appPackage;
        this.policy = new NotificationPolicy(System.currentTimeMillis(), messagesOnly, System::getenv);
        this.original = original;
    }

    public static void install(String appPackage, boolean messagesOnly) throws ReflectiveOperationException {
        Class<?> api = Class.forName("android.app.INotificationManager");
        Object original = NotificationManager.class.getMethod("getService").invoke(null);
        if (original == null) throw new IllegalStateException("missing hosted NotificationManager");
        Field service = NotificationManager.class.getDeclaredField("sService");
        service.setAccessible(true);
        service.set(null, Proxy.newProxyInstance(api.getClassLoader(), new Class<?>[] { api },
                new NotificationBridge(appPackage, messagesOnly, original)));
    }

    private Parcelable copy(Parcelable channel) {
        if (channel == null) return null;
        Parcel parcel = Parcel.obtain();
        try {
            channel.writeToParcel(parcel, 0);
            parcel.setDataPosition(0);
            return (Parcelable) channelCreator.createFromParcel(parcel);
        } finally {
            parcel.recycle();
        }
    }

    @Override public synchronized Object invoke(Object proxy, Method method, Object[] args) throws Throwable {
        if (args != null && args.length != 0 && appPackage.equals(args[0])) {
            switch (method.getName()) {
                case "areNotificationsEnabledForPackage":
                    return true; // delivery remains subject to Aurora's notification settings
                case "createNotificationChannels":
                    if (args[1] != null) {
                        for (Object channel : (List<?>) sliceList.invoke(args[1])) {
                            if (!channelType.isInstance(channel)) continue;
                            String id = (String) channelId.invoke(channel);
                            if (id != null && id.length() <= 1024
                                    && (channels.containsKey(id) || channels.size() < MAX_CHANNELS)) {
                                channels.put(id, copy((Parcelable) channel));
                            }
                        }
                    }
                    return null;
                case "getNotificationChannels": {
                    List<Parcelable> result = new ArrayList<>(channels.size());
                    for (Parcelable channel : channels.values()) result.add(copy(channel));
                    return newSlice.newInstance(result);
                }
                case "getNotificationChannel": return copy(channels.get(args[3]));
                case "deleteNotificationChannel": channels.remove(args[1]); return null;
                case "getAppActiveNotifications": return newSlice.newInstance(Collections.emptyList());
                case "enqueueNotificationWithTag":
                    post((int) args[3], (String) args[2], (Notification) args[4]);
                    return null;
                case "cancelNotificationWithTag":
                    send(CANCEL, (int) args[3], (String) args[2], null, null, PRIVATE, true);
                    return null;
                case "cancelAllNotifications":
                    send(CANCEL_ALL, 0, null, null, null, PRIVATE, true);
                    return null;
            }
        }
        switch (method.getName()) {
            case "equals": return proxy == args[0];
            case "hashCode": return System.identityHashCode(proxy);
            case "toString": return "PenguDroid NotificationManager";
            default:
                try {
                    return method.invoke(original, args);
                } catch (InvocationTargetException e) {
                    throw e.getCause();
                }
        }
    }

    @SuppressWarnings("deprecation") // Bundle.get and getParcelableArray also work before API 33.
    private void post(int id, String tag, Notification notification) throws ReflectiveOperationException {
        if (notification == null) return;
        String channelName = (String) notificationChannel.invoke(notification);
        Parcelable channel = channels.get(channelName);
        int level = channel == null ? 3 : (int) importance.invoke(channel);
        String group = channel == null ? null : (String) channelGroup.invoke(channel);
        Bundle fields = (Bundle) extras.get(notification);
        Boolean isGroup = null;
        String chatType = null;
        Parcelable[] messages = null;
        if (fields != null) {
            Object groupFlag = fields.get("android.isGroupConversation");
            if (groupFlag instanceof Boolean) isGroup = (Boolean) groupFlag;
            Object type = fields.get("chat_type");
            if (!(type instanceof String)) type = fields.get("chatType");
            if (type instanceof String) chatType = (String) type;
            messages = fields.getParcelableArray("android.messages");
        }
        NotificationPolicy.Kind kind = NotificationPolicy.classify(appPackage, notification.category,
                notification.flags, channelName, group, chatType, isGroup, messages != null);
        // MessagingStyle can be rebuilt with a fresh Notification.when on
        // every launch. Its newest actual message is the relevant event.
        long latest = 0;
        if (messages != null && messages.length != 0) {
            // Compare only local MessagingStyle attribution, never the message
            // body. Missing or mixed senders cannot establish a broadcast.
            CharSequence conversation = NotificationPolicy.mayBeMaxFeed(
                    appPackage, kind, isGroup, channelName, chatType)
                    ? fields.getCharSequence("android.conversationTitle") : null;
            boolean allFromConversation = conversation != null && conversation.length() > 0;
            for (Parcelable message : messages) {
                if (!(message instanceof Bundle)) {
                    allFromConversation = false;
                    continue;
                }
                Bundle entry = (Bundle) message;
                latest = Math.max(latest, entry.getLong("time"));
                if (allFromConversation)
                    allFromConversation = android.text.TextUtils.equals(conversation, entry.getCharSequence("sender"));
            }
            if (allFromConversation) kind = NotificationPolicy.Kind.CHANNEL;
        }
        NotificationPolicy.Decision decision = policy.decide(kind, notification.category,
                notification.flags, level, latest > 0 ? latest : notification.when);
        if (policy.trace) {
            System.err.println("notifications: kind=" + kind + " decision=" + decision
                    + " category=" + NotificationPolicy.categoryName(notification.category)
                    + " importance=" + level + " messagingStyle=" + (messages != null)
                    + " group=" + isGroup + " messageTime=" + (latest > 0));
        }
        if (decision != NotificationPolicy.Decision.POST) {
            // A filtered replacement must also withdraw the old banner.
            send(CANCEL, id, tag, null, null, PRIVATE, true);
            return;
        }
        int androidVisibility = visibility.getInt(notification); // -1 secret, 0 private, 1 public
        if (androidVisibility == -1) {
            send(POST, id, tag, "", "", SECRET, true);
            return;
        }
        String title = text(fields, "android.title", 512);
        String body = text(fields, "android.bigText", 4096);
        if (body.isEmpty()) body = text(fields, "android.text", 4096);
        if (body.isEmpty()) body = bounded(notification.tickerText, 4096);
        send(POST, id, tag, title, body, androidVisibility == 1 ? PUBLIC : PRIVATE, level <= 2);
    }

    private static String text(Bundle fields, String key, int limit) {
        return fields == null ? "" : bounded(fields.getCharSequence(key), limit);
    }

    private static String bounded(CharSequence value, int limit) {
        if (value == null) return "";
        int end = Math.min(value.length(), limit);
        if (end > 0 && end < value.length() && Character.isHighSurrogate(value.charAt(end - 1))) end--;
        return value.subSequence(0, end).toString();
    }
}
