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
        manager.cancelAll();
        System.out.println("NOTIFICATION_FILTER fixture complete");
    }

    private void post(NotificationManager manager, int id, String category, int visibility) {
        Notification notification = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_dialog_info)
                .setContentTitle("Synthetic sender")
                .setContentText("Synthetic text")
                .setCategory(category)
                .setVisibility(visibility)
                .build();
        manager.notify(id, notification);
    }
}
