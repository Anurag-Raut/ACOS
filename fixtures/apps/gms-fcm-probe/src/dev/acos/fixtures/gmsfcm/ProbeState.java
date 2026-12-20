package dev.acos.fixtures.gmsfcm;

import android.content.Intent;
import android.os.Bundle;

import java.util.TreeSet;

/**
 * Shared receiver counters for the FCM probe. Control broadcasts and pushes
 * are counted separately so a same-UID control delivery never looks like a
 * push delivery.
 */
final class ProbeState {
    private static int controlExported;
    private static int controlPrivate;
    private static int controlMissingGrant;
    private static int pushExported;
    private static int pushPrivate;
    private static int pushMissingGrant;

    private ProbeState() {
    }

    static synchronized int recordControl(String receiver) {
        if ("exported".equals(receiver)) {
            return ++controlExported;
        }
        if ("private".equals(receiver)) {
            return ++controlPrivate;
        }
        if ("missing_grant".equals(receiver)) {
            return ++controlMissingGrant;
        }
        throw new IllegalArgumentException("unknown receiver " + receiver);
    }

    static synchronized int recordPush(String receiver) {
        if ("exported".equals(receiver)) {
            return ++pushExported;
        }
        if ("private".equals(receiver)) {
            return ++pushPrivate;
        }
        if ("missing_grant".equals(receiver)) {
            return ++pushMissingGrant;
        }
        throw new IllegalArgumentException("unknown receiver " + receiver);
    }

    static synchronized int pushCount(String receiver) {
        if ("exported".equals(receiver)) {
            return pushExported;
        }
        if ("private".equals(receiver)) {
            return pushPrivate;
        }
        if ("missing_grant".equals(receiver)) {
            return pushMissingGrant;
        }
        throw new IllegalArgumentException("unknown receiver " + receiver);
    }

    static synchronized String pushCounts() {
        return "exported=" + pushExported
                + " private=" + pushPrivate
                + " missing_grant=" + pushMissingGrant;
    }

    static String describeData(Intent intent) {
        Bundle extras = intent.getExtras();
        if (extras == null) {
            return "";
        }
        StringBuilder builder = new StringBuilder();
        for (String key : new TreeSet<String>(extras.keySet())) {
            if ("google.message_id".equals(key) || "from".equals(key)) {
                continue;
            }
            if (builder.length() > 0) {
                builder.append(',');
            }
            builder.append(key).append('=').append(String.valueOf(extras.get(key)));
        }
        return builder.toString();
    }
}
