package com.stremio.mobile.server;

import android.content.Context;

public final class JniStreamingServerController {
    private JniStreamingServerController() {}

    public static native String startServerNative(
            Context context,
            String configDir,
            String cacheDir,
            int port
    );

    public static native void stopServerNative();

    public static native String getServerUrlNative();

    public static native String authorizeLocalMediaUrlNative(String raw);
    public static native boolean startSourcePreviewNative(long token, String candidates);
    public static native String takeSourcePreviewNative(long token);
    public static native int startupRangeFlagsNative(String hash, int fileIndex, long stallMs);
    public static native String startupRangeDiagnosticsNative(String hash, int fileIndex);
    public static native String recentStorageFailureNative(String hash);
    public static native void cancelSourcePreviewNative(long token);
}
