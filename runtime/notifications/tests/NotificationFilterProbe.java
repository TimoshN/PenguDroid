package org.pengudroid.notificationprobe;

import android.app.Application;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;

/** Synthetic posts for exercising the Android-to-host notification bridge. */
public final class NotificationFilterProbe extends Application {
    private static final String CHANNEL = "notification-filter-fixture";

    @Override public void onCreate() {
        super.onCreate();
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL, "Synthetic test", NotificationManager.IMPORTANCE_DEFAULT));
        post(manager, 1, Notification.CATEGORY_MESSAGE, Notification.VISIBILITY_PRIVATE);
        post(manager, 2, Notification.CATEGORY_TRANSPORT, Notification.VISIBILITY_PUBLIC);
        post(manager, 3, null, Notification.VISIBILITY_PRIVATE);
        post(manager, 4, Notification.CATEGORY_SERVICE, Notification.VISIBILITY_PRIVATE);
        post(manager, 1, Notification.CATEGORY_TRANSPORT, Notification.VISIBILITY_PUBLIC);
        post(manager, 5, Notification.CATEGORY_MESSAGE, Notification.VISIBILITY_SECRET);
        manager.cancel(5);
        manager.notify(6, base().setCategory(Notification.CATEGORY_MESSAGE)
                .setGroup("probe").setGroupSummary(true).build());
        manager.notify(7, base().setCategory(Notification.CATEGORY_MESSAGE)
                .setWhen(System.currentTimeMillis() - 86400000L).build());
        manager.notify(8, base().setCategory(Notification.CATEGORY_MESSAGE)
                .setStyle(new Notification.MessagingStyle("Me")
                    .addMessage("Older", System.currentTimeMillis() - 86400000L, "Sender")).build());
        manager.notify(8, base().setCategory(Notification.CATEGORY_MESSAGE)
                .setStyle(new Notification.MessagingStyle("Me")
                    .addMessage("Older", System.currentTimeMillis() - 86400000L, "Sender")
                    .addMessage("Fresh", System.currentTimeMillis(), "Sender")).build());
        manager.cancelAll();
        System.out.println("NOTIFICATION_FILTER fixture complete");
    }

    private Notification.Builder base() {
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Synthetic sender")
                .setContentText("Synthetic text");
    }

    private void post(NotificationManager manager, int id, String category, int visibility) {
        Notification notification = base().setCategory(category)
                .setVisibility(visibility)
                .build();
        manager.notify(id, notification);
    }
}
