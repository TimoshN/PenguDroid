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
    private final boolean messagesOnly;
    private final Object original;
    private final Field extras = Notification.class.getField("extras");
    private final Field visibility = Notification.class.getField("visibility");
    private final Method notificationChannel = Notification.class.getMethod("getChannelId");
    private final Class<?> channelType = Class.forName("android.app.NotificationChannel");
    private final Method channelId = channelType.getMethod("getId");
    private final Method importance = channelType.getMethod("getImportance");
    private final Parcelable.Creator<?> channelCreator =
            (Parcelable.Creator<?>) channelType.getField("CREATOR").get(null);
    private final Class<?> slice = Class.forName("android.content.pm.ParceledListSlice");
    private final Constructor<?> newSlice = slice.getConstructor(List.class);
    private final Method sliceList = slice.getMethod("getList");
    private final Map<String, Parcelable> channels = new LinkedHashMap<>();

    private NotificationBridge(String appPackage, boolean messagesOnly, Object original)
            throws ReflectiveOperationException {
        this.appPackage = appPackage;
        this.messagesOnly = messagesOnly;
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

    private void post(int id, String tag, Notification notification) throws ReflectiveOperationException {
        if (notification == null) return;
        if (Notification.CATEGORY_TRANSPORT.equals(notification.category)
                || (messagesOnly && !Notification.CATEGORY_MESSAGE.equals(notification.category))) {
            // A filtered update can replace a previously forwarded message
            // with the same key. Remove that entry instead of leaving it stale.
            send(CANCEL, id, tag, null, null, PRIVATE, true);
            return;
        }
        Parcelable channel = channels.get(notificationChannel.invoke(notification));
        int level = channel == null ? 3 : (int) importance.invoke(channel);
        if (level == 0) return;
        int androidVisibility = visibility.getInt(notification); // -1 secret, 0 private, 1 public
        if (androidVisibility == -1) {
            send(POST, id, tag, "", "", SECRET, true);
            return;
        }
        Bundle fields = (Bundle) extras.get(notification);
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
