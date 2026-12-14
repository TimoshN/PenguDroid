// SPDX-License-Identifier: Apache-2.0

import android.os.Binder;
import android.os.IBinder;
import android.os.Parcel;
import android.os.ParcelFileDescriptor;
import android.os.RemoteException;

import java.io.IOException;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/** A fixed Binder contract for the two diagnostic packages only. */
public final class BinderIsolationProbe {
    private static final String DESCRIPTOR = "org.pengudroid.IsolationProbe";
    private static final String CALLBACK = DESCRIPTOR + ".Callback";
    private static final int RUN = IBinder.FIRST_CALL_TRANSACTION;
    private static final int CLOSE = RUN + 1;
    private static final int EXPECTED = 41;
    private static final int CANARY = 73;

    static native long startServer(int socket, IBinder root);
    static native void stopServer(long server);
    static native IBinder connect(int socket);

    private static void runServer(int socket) throws Exception {
        ArtIsolationProbe.main(new String[0]);
        CountDownLatch close = new CountDownLatch(1);
        Binder root = new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                    throws RemoteException {
                if (code != RUN && code != CLOSE) {
                    return super.onTransact(code, data, reply, flags);
                }
                data.enforceInterface(DESCRIPTOR);
                if (code == CLOSE) {
                    data.enforceNoDataAvail();
                    close.countDown();
                    return true;
                }
                int value = data.readInt();
                IBinder callback = data.readStrongBinder();
                ParcelFileDescriptor fd = data.readTypedObject(ParcelFileDescriptor.CREATOR);
                data.enforceNoDataAvail();
                if (value != EXPECTED || callback == null || fd == null || reply == null) {
                    if (fd != null) {
                        try { fd.close(); } catch (IOException ignored) { }
                    }
                    throw new IllegalArgumentException("unexpected probe arguments");
                }
                try (ParcelFileDescriptor.AutoCloseInputStream input =
                             new ParcelFileDescriptor.AutoCloseInputStream(fd)) {
                    if (input.read() != CANARY || input.read() != -1) {
                        throw new IllegalArgumentException("unexpected test pipe bytes");
                    }
                } catch (IOException e) {
                    throw new IllegalStateException("test pipe read failed", e);
                }
                Parcel cb = Parcel.obtain(callback);
                Parcel answer = Parcel.obtain();
                try {
                    cb.writeInterfaceToken(CALLBACK);
                    cb.writeInt(value + 1);
                    if (!callback.transact(RUN, cb, answer, 0)) {
                        throw new IllegalStateException("callback was not delivered");
                    }
                    answer.readException();
                } finally {
                    answer.recycle();
                    cb.recycle();
                }
                reply.writeNoException();
                reply.writeInt(value + 2);
                System.out.println("BINDER_SERVER_RECEIVED_PIPE_AND_CALLED_BACK");
                return true;
            }
        };
        root.attachInterface(null, DESCRIPTOR);
        long server = startServer(socket, root);
        if (server == 0) {
            throw new IllegalStateException("Binder RPC server did not start");
        }
        try {
            if (!close.await(14, TimeUnit.SECONDS)) {
                throw new IllegalStateException("no Binder shutdown request");
            }
        } finally {
            stopServer(server);
        }
        System.out.println("BINDER_SERVER_STOPPED");
    }

    private static void runClient(int socket) throws Exception {
        IBinder service = connect(socket);
        if (service == null || !DESCRIPTOR.equals(service.getInterfaceDescriptor())) {
            throw new IllegalStateException("companion Binder endpoint not found");
        }
        AtomicInteger callbackValue = new AtomicInteger(-1);
        CountDownLatch death = new CountDownLatch(1);
        service.linkToDeath(death::countDown, 0);
        Binder callback = new Binder() {
            @Override
            protected boolean onTransact(int code, Parcel data, Parcel reply, int flags)
                    throws RemoteException {
                if (code != RUN) {
                    return super.onTransact(code, data, reply, flags);
                }
                data.enforceInterface(CALLBACK);
                callbackValue.set(data.readInt());
                data.enforceNoDataAvail();
                reply.writeNoException();
                return true;
            }
        };
        ParcelFileDescriptor[] pipe = ParcelFileDescriptor.createPipe();
        Parcel request = Parcel.obtain(service);
        Parcel response = Parcel.obtain();
        try (ParcelFileDescriptor read = pipe[0];
             ParcelFileDescriptor.AutoCloseOutputStream write =
                     new ParcelFileDescriptor.AutoCloseOutputStream(pipe[1])) {
            write.write(CANARY);
            write.close(); // the peer must see EOF after the one synthetic byte
            request.writeInterfaceToken(DESCRIPTOR);
            request.writeInt(EXPECTED);
            request.writeStrongBinder(callback);
            request.writeTypedObject(read, 0);
            if (!service.transact(RUN, request, response, 0)) {
                throw new IllegalStateException("Binder RPC transaction not delivered");
            }
            response.readException();
            if (response.readInt() != EXPECTED + 2 || callbackValue.get() != EXPECTED + 1) {
                throw new IllegalStateException("wrong Binder reply or callback");
            }
            System.out.println("BINDER_REPLY_CALLBACK_FD_OK");
        } finally {
            response.recycle();
            request.recycle();
        }
        Parcel stop = Parcel.obtain(service);
        try {
            stop.writeInterfaceToken(DESCRIPTOR);
            if (!service.transact(CLOSE, stop, null, IBinder.FLAG_ONEWAY)) {
                throw new IllegalStateException("Binder RPC close not delivered");
            }
        } finally {
            stop.recycle();
        }
        if (!death.await(6, TimeUnit.SECONDS)) {
            throw new IllegalStateException("Binder death was not delivered");
        }
        System.out.println("BINDER_DEATH_OK");
    }

    public static void main(String[] args) throws Exception {
        System.load(System.getenv("PENGUDROID_PROBE_RPC_LIBRARY"));
        int socket = Integer.parseInt(System.getenv("PENGUDROID_PROBE_RPC_FD"));
        String role = System.getenv("PENGUDROID_PROBE_RPC_ROLE");
        if ("server".equals(role))
            runServer(socket);
        else if ("client".equals(role))
            runClient(socket);
        else if ("widget-server".equals(role))
            WidgetEngineProbe.runServer(socket);
        else if ("widget-client".equals(role))
            WidgetEngineProbe.runClient(socket);
        else
            throw new IllegalArgumentException("invalid probe role");
    }
}
