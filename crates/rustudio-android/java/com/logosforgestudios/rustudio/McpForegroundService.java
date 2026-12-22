package com.logosforgestudios.rustudio;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.graphics.drawable.Icon;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

public class McpForegroundService extends Service {
    public static final String ACTION_START =
            "com.logosforgestudios.rustudio.action.MCP_SERVER_START";
    public static final String ACTION_STOP =
            "com.logosforgestudios.rustudio.action.MCP_SERVER_STOP";

    private static final String TAG = "RustudioMcp";
    private static final String CHANNEL_ID = "rustudio_mcp_server";
    private static final String CHANNEL_NAME = "Rustudio MCP Server";
    private static final String CHANNEL_DESC = "MCP server running in background";
    private static final int NOTIFICATION_ID = 0x52534D43;

    @Override
    public void onCreate() {
        super.onCreate();
        ensureNotificationChannel();
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && ACTION_STOP.equals(intent.getAction())) {
            stopForegroundSafe();
            stopSelf();
            return START_NOT_STICKY;
        }
        if (!startForegroundSafe()) {
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onTaskRemoved(Intent rootIntent) {
        stopForegroundSafe();
        stopSelf();
        super.onTaskRemoved(rootIntent);
    }

    @Override
    public void onDestroy() {
        stopForegroundSafe();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void ensureNotificationChannel() {
        if (Build.VERSION.SDK_INT < 26) {
            return;
        }
        try {
            NotificationManager nm =
                    (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) {
                return;
            }
            NotificationChannel channel = new NotificationChannel(
                    CHANNEL_ID,
                    CHANNEL_NAME,
                    NotificationManager.IMPORTANCE_LOW
            );
            channel.setDescription(CHANNEL_DESC);
            channel.setShowBadge(false);
            channel.setSound(null, null);
            channel.enableVibration(false);
            channel.enableLights(false);
            nm.createNotificationChannel(channel);
        } catch (Throwable t) {
            Log.w(TAG, "Failed to create MCP notification channel", t);
        }
    }

    private Notification buildNotification() {
        Notification.Builder builder = new Notification.Builder(this, CHANNEL_ID);
        int icon = android.R.drawable.stat_notify_sync;
        try {
            if (getApplicationInfo() != null && getApplicationInfo().icon != 0) {
                icon = getApplicationInfo().icon;
            }
        } catch (Throwable ignored) {
        }
        builder.setSmallIcon(icon)
                .setContentTitle(CHANNEL_NAME)
                .setContentText(CHANNEL_DESC)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setVisibility(Notification.VISIBILITY_PUBLIC);
        try {
            Intent launch = new Intent(this, RustudioActivity.class);
            launch.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
            int piFlags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
            PendingIntent pi = PendingIntent.getActivity(this, 0, launch, piFlags);
            if (pi != null) {
                builder.setContentIntent(pi);
            }
        } catch (Throwable ignored) {
        }
        try {
            Intent stopIntent = new Intent(this, McpForegroundService.class);
            stopIntent.setAction(ACTION_STOP);
            int piFlags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
            PendingIntent stopPi = PendingIntent.getService(this, 1, stopIntent, piFlags);
            if (stopPi != null) {
                Notification.Action stopAction = new Notification.Action.Builder(
                        Icon.createWithResource(this, android.R.drawable.ic_menu_close_clear_cancel),
                        "Stop",
                        stopPi
                ).build();
                builder.addAction(stopAction);
            }
        } catch (Throwable ignored) {
        }
        return builder.build();
    }

    public void onTimeout(int startId) {
        stopForegroundSafe();
        stopSelf();
    }

    public void onTimeout(int startId, int fgsType) {
        stopForegroundSafe();
        stopSelf();
    }

    private boolean startForegroundSafe() {
        try {
            ensureNotificationChannel();
            Notification notification = buildNotification();
            if (Build.VERSION.SDK_INT >= 29) {
                startForeground(
                        NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                );
            } else {
                startForeground(NOTIFICATION_ID, notification);
            }
            return true;
        } catch (Throwable t) {
            Log.w(TAG, "Unable to promote McpForegroundService to foreground", t);
            return false;
        }
    }

    private void stopForegroundSafe() {
        try {
            stopForeground(STOP_FOREGROUND_REMOVE);
        } catch (Throwable ignored) {
        }
    }
}
