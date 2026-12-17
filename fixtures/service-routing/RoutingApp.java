package org.pengudroid.servicerouting;

import android.app.Application;
import android.app.Service;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.os.Binder;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.Messenger;
import android.os.RemoteException;
import android.util.Log;

/** Bind two incompatible services before the hosted service worker starts. */
public final class RoutingApp extends Application {
    public static final class Messages extends Service {
        @Override public IBinder onBind(Intent intent) {
            return new Messenger(new Handler(getMainLooper())).getBinder();
        }
    }

    public static final class Database extends Service {
        @Override public IBinder onBind(Intent intent) {
            Binder binder = new Binder();
            binder.attachInterface(null, "test.IDatabase");
            return binder;
        }
    }

    private final Handler main = new Handler(Looper.getMainLooper());
    private int delivered;

    private void fail(String message) {
        Log.e("ServiceRouting", "FAIL: " + message);
        System.exit(2);
    }

    private ServiceConnection bind(final Class<?> service, final String descriptor) {
        ServiceConnection connection = new ServiceConnection() {
            boolean called;
            @Override public void onServiceConnected(ComponentName name, IBinder binder) {
                try {
                    if (called || descriptor == null || !service.getName().equals(name.getClassName())
                            || !descriptor.equals(binder.getInterfaceDescriptor())
                            || Looper.myLooper() != Looper.getMainLooper()) {
                        fail("wrong recipient or duplicate: " + name + " -> " + descriptor);
                    }
                } catch (RemoteException e) {
                    fail(e.toString());
                }
                called = true;
                if (++delivered == 3) {
                    main.postDelayed(() -> {
                        Log.i("ServiceRouting", "PASS: three targeted callbacks, one cancelled");
                        System.exit(0);
                    }, 300);
                }
            }
            @Override public void onServiceDisconnected(ComponentName name) {
                fail("unexpected disconnect: " + name);
            }
        };
        if (!bindService(new Intent(this, service), connection, BIND_AUTO_CREATE)) {
            fail("bind rejected: " + service);
        }
        return connection;
    }

    @Override public void onCreate() {
        super.onCreate();
        main.postDelayed(() -> fail("timed out after " + delivered + " callbacks"), 10000);
        bind(Messages.class, "android.os.IMessenger");
        bind(Database.class, "test.IDatabase");
        unbindService(bind(Database.class, null));
        bind(Messages.class, "android.os.IMessenger");
    }
}
