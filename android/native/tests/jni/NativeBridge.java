package app.maimai.qr;

import java.util.Arrays;
import java.util.HexFormat;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;

public final class NativeBridge {
    native long nativeCreate(Host host, boolean experimental);
    native void nativeClose(long handle);
    native int nativeSetForeground(long handle, boolean foreground);
    native int nativeStartLogin(long handle, boolean confirmed);
    native int nativeRestoreSession(long handle);
    native int nativeShowFixture(long handle, byte[] image);
    native int nativeOfflineDiagnostics(long handle);

    record Event(String name, String fields, byte[] image) {}

    public static final class Host {
        final LinkedBlockingQueue<Event> events = new LinkedBlockingQueue<>();
        final byte[] invalidSession = new byte[] { 42, 42, 42 };

        public void onNativeEvent(String name, String fields, byte[] image) {
            events.add(new Event(name, fields, image));
        }

        public byte[] loadNativeData(int kind) { return kind == 1 ? invalidSession : null; }
        public boolean saveNativeData(int kind, byte[] data) { throw new AssertionError(); }
        public boolean runNativeStorageDiagnostics() {
            return Thread.currentThread() != mainThread;
        }

        private final Thread mainThread = Thread.currentThread();

        Event receive(String name, String marker) throws InterruptedException {
            Event event = events.poll(10, TimeUnit.SECONDS);
            check(event != null && event.name.equals(name) && event.fields.contains(marker));
            return event;
        }
    }

    private static void check(boolean ok) {
        if (!ok) throw new AssertionError("JNI fixture failed");
    }

    public static void main(String[] args) throws Exception {
        System.load(args[0]);
        NativeBridge bridge = new NativeBridge();
        Host host = new Host();
        long handle = bridge.nativeCreate(host, false);
        check(handle != 0 && bridge.nativeCreate(new Host(), false) == 0);
        try {
            check(bridge.nativeStartLogin(handle, false) != 0);
            check(bridge.nativeStartLogin(handle, true) == 0);
            host.receive("status", "login_offline_only");
            check(bridge.nativeRestoreSession(handle) == 0);
            host.receive("status", "login_offline_only");
            check(bridge.nativeOfflineDiagnostics(handle) == 0);
            check(host.receive("diagnostic", "\"jni\":true").fields.contains("\"storage\":true"));
            byte[] png = HexFormat.of().parseHex(
                "89504e470d0a1a0a0000000d4948445200000001000000010804000000b51c0c020000000b4944415478da6364f80f00010501012718e3660000000049454e44ae426082");
            check(bridge.nativeShowFixture(handle, png) == 0);
            check(Arrays.equals(host.receive("image", "offline-fixture").image, png));
            check(bridge.nativeShowFixture(handle, new byte[] { 0 }) == 0);
            host.receive("status", "image_unavailable");
        } finally {
            bridge.nativeClose(handle);
        }
        check(bridge.nativeStartLogin(handle, true) != 0);
        long trial = 0;
        for (int i = 0; i < 50 && trial == 0; i++) {
            trial = bridge.nativeCreate(host, true);
            if (trial == 0) Thread.sleep(20);
        }
        check(trial != 0);
        try {
            check(bridge.nativeStartLogin(trial, false) != 0);
            check(bridge.nativeRestoreSession(trial) != 0);
            check(bridge.nativeSetForeground(trial, true) == 0);
            host.receive("limits", "observationMs");
            // Invalid fixture cannot reach the account network code.
            check(bridge.nativeRestoreSession(trial) == 0);
            host.receive("status", "session_storage_error");
            check(Arrays.equals(host.invalidSession, new byte[3]));
        } finally {
            bridge.nativeClose(trial);
        }
        System.out.println("JNI attach/detach, offline and consent gates, zeroing and lifecycle passed");
    }
}
