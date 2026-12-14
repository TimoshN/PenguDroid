// SPDX-License-Identifier: Apache-2.0

import java.io.FileInputStream;
import java.io.FileNotFoundException;
import java.net.DatagramSocket;
import java.net.SocketAddress;
import java.net.SocketException;

/** Benign ART payload: it never reads the canary, sends packets or loads an APK. */
public final class ArtIsolationProbe {
    public static void main(String[] args) throws Exception {
        String canary = System.getenv("PENGUDROID_PROBE_CANARY");
        if (canary == null || !canary.endsWith("/PenguDroidIsolationProbe/foreground-canary")) {
            throw new IllegalStateException("missing synthetic canary path");
        }
        try (FileInputStream ignored = new FileInputStream(canary)) {
            throw new IllegalStateException("ART opened the foreground canary");
        } catch (FileNotFoundException expected) {
            System.out.println("ART_CANARY_DENIED");
        }
        try (DatagramSocket ignored = new DatagramSocket((SocketAddress) null)) {
            throw new IllegalStateException("ART opened an Internet socket");
        } catch (SocketException expected) {
            System.out.println("ART_INET_SOCKET_DENIED");
        }
        System.out.println("ART_ISOLATION_OK");
    }
}
