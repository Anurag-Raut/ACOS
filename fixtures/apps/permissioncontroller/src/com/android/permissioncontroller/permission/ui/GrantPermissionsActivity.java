package com.android.permissioncontroller.permission.ui;

import android.app.Activity;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.pm.PermissionGroupInfo;
import android.content.pm.PermissionInfo;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import com.android.permissioncontroller.R;

import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.HashMap;
import java.util.List;
import java.util.Map;

/**
 * SYSUI1: the permission dialog, as the guest system app the framework's own
 * request path names.
 *
 * <p>{@code Activity.requestPermissions} builds
 * {@code ACTION_REQUEST_PERMISSIONS} addressed to
 * {@code com.android.permissioncontroller}
 * ({@code PackageManager.buildRequestPermissionsIntent},
 * {@code PackageManager.java:7049}) and starts it for a result. This activity is
 * what the host resolves that intent to; it runs in its own guest process and
 * answers with the AOSP result shape:
 *
 * <ul>
 *   <li>{@code EXTRA_REQUEST_PERMISSIONS_NAMES} — the requested permissions, and
 *   <li>{@code EXTRA_REQUEST_PERMISSIONS_RESULTS} — one
 *       {@code PERMISSION_GRANTED}/{@code PERMISSION_DENIED} per name,
 * </ul>
 *
 * which {@code Activity.dispatchRequestPermissionsResult}
 * ({@code Activity.java:9480}) turns into
 * {@code onRequestPermissionsResult(requestCode, permissions, grantResults)}.
 *
 * <p>A real controller asks {@code IPermissionManager} for the state it cannot
 * query itself. This app cannot reach the hidden interface, so the host passes
 * the same facts in the launch ({@code acos.permission.GRANTED},
 * {@code acos.permission.FIXED} and {@code acos.permission.USER_SET}), and the
 * dialog does what API 34 {@code GrantPermissionsActivity} does with them: it
 * shows one permission group per page in AOSP order, uses the API 34 group
 * title and button set, selects "Don't allow & don't ask again" for a user-set
 * group, skips a fixed group, and grants already-granted groups immediately.
 *
 * <p>The deny button returns {@code android.content.pm.extra.
 * REQUEST_PERMISSIONS_NEVER_ASK_AGAIN}; the host applies
 * {@code FLAG_PERMISSION_USER_FIXED} for it (a device's controller calls
 * {@code updatePermissionFlags} itself).
 */
public class GrantPermissionsActivity extends Activity {
    private static final String TAG = "AcosPermController";
    private static final String GROUP_PREFIX = "android.permission-group.";
    private static final String FINE_LOCATION = "android.permission.ACCESS_FINE_LOCATION";

    /** {@code PackageManager.EXTRA_REQUEST_PERMISSIONS_NAMES}. */
    public static final String EXTRA_NAMES = "android.content.pm.extra.REQUEST_PERMISSIONS_NAMES";
    /** {@code PackageManager.EXTRA_REQUEST_PERMISSIONS_RESULTS}. */
    public static final String EXTRA_RESULTS = "android.content.pm.extra.REQUEST_PERMISSIONS_RESULTS";
    /** ACOS system-app result contract: the "Don't ask again" answer. */
    public static final String EXTRA_NEVER_ASK_AGAIN =
            "android.content.pm.extra.REQUEST_PERMISSIONS_NEVER_ASK_AGAIN";
    /** ACOS system-app launch contract: permissions already granted. */
    public static final String EXTRA_GRANTED = "acos.permission.GRANTED";
    /** ACOS system-app launch contract: permissions denied "don't ask again". */
    public static final String EXTRA_FIXED = "acos.permission.FIXED";
    /** ACOS system-app launch contract: permissions with FLAG_PERMISSION_USER_SET. */
    public static final String EXTRA_USER_SET = "acos.permission.USER_SET";
    /** ACOS system-app launch contract: the requesting package. */
    public static final String EXTRA_CALLING_PACKAGE = "acos.permission.CALLING_PACKAGE";

    private String[] permissions = new String[0];
    private String[] granted = new String[0];
    private String[] fixed = new String[0];
    private String[] userSet = new String[0];
    private String callingPackage;
    private String appLabel;
    private int[] results = new int[0];
    private final List<String> pages = new ArrayList<>();
    private final Map<String, List<String>> groupPermissions = new HashMap<>();
    private final Map<String, String> groupCache = new HashMap<>();
    private int pageIndex;
    private boolean neverAskAgain;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent request = getIntent();
        permissions = strings(request.getStringArrayExtra(EXTRA_NAMES));
        granted = strings(request.getStringArrayExtra(EXTRA_GRANTED));
        fixed = strings(request.getStringArrayExtra(EXTRA_FIXED));
        userSet = strings(request.getStringArrayExtra(EXTRA_USER_SET));
        callingPackage = request.getStringExtra(EXTRA_CALLING_PACKAGE);
        appLabel = appLabel(callingPackage);
        Log.i(TAG, "created names=" + names() + " granted=" + join(granted) + " fixed=" + join(fixed)
                + " package=" + callingPackage);

        int[] auto = autoResults();
        // `allRequestedPermissionsGranted`: when nothing is left to ask the real
        // controller grants and finishes without drawing anything.
        if (!hasOpenQuestion()) {
            Log.i(TAG, "nothing to ask, returning results " + describe(auto));
            // CR1FIX2 #3 (test-only): a splash/trampoline does a little work
            // between `super.onCreate()` and `finish()`. The finish-in-onCreate
            // test sets ACOS_TEST_FINISH_DELAY_MS to widen that window; normal
            // sessions leave it unset, so the shipped dialog never waits.
            String delay = System.getenv("ACOS_TEST_FINISH_DELAY_MS");
            if (delay != null) {
                try {
                    android.os.SystemClock.sleep(Long.parseLong(delay.trim()));
                } catch (NumberFormatException ignored) {
                }
            }
            answer(auto, anyAutoDenied());
            return;
        }

        results = new int[permissions.length];
        for (int i = 0; i < permissions.length; i++) {
            results[i] = isAutoDenied(permissions[i])
                    ? PackageManager.PERMISSION_DENIED
                    : PackageManager.PERMISSION_GRANTED;
        }
        for (String permission : permissions) {
            String group = groupOf(permission);
            List<String> list = groupPermissions.get(group);
            if (list == null) {
                list = new ArrayList<>();
                groupPermissions.put(group, list);
            }
            list.add(permission);
        }
        for (String group : groupPermissions.keySet()) {
            if (hasOpenQuestion(group)) {
                pages.add(group);
            }
        }
        Collections.sort(pages, new Comparator<String>() {
            @Override
            public int compare(String first, String second) {
                boolean firstOneTime = isOneTimeGroup(first);
                boolean secondOneTime = isOneTimeGroup(second);
                if (firstOneTime != secondOneTime) {
                    return firstOneTime ? -1 : 1;
                }
                return first.compareTo(second);
            }
        });

        setContentView(R.layout.permission_dialog);
        Button allow = (Button) findViewById(R.id.allow_button);
        Button allowOneTime = (Button) findViewById(R.id.allow_one_time_button);
        Button deny = (Button) findViewById(R.id.deny_button);
        allow.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                onPageAnswer(true, false);
            }
        });
        allowOneTime.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                onPageAnswer(true, false);
            }
        });
        deny.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View view) {
                onPageAnswer(false, groupIsUserSet(pages.get(pageIndex)));
            }
        });
        showPage(0);
    }

    private void showPage(int index) {
        pageIndex = index;
        String group = pages.get(index);
        ((TextView) findViewById(R.id.title)).setText(titleForGroup(group));
        int[] rowIds = {R.id.permission_0, R.id.permission_1, R.id.permission_2};
        for (int rowId : rowIds) {
            findViewById(rowId).setVisibility(View.GONE);
        }
        List<String> list = groupPermissions.get(group);
        for (int i = 0; i < list.size() && i < rowIds.length; i++) {
            TextView row = (TextView) findViewById(rowIds[i]);
            String permission = list.get(i);
            row.setText(label(permission) + autoSuffix(permission));
            row.setVisibility(View.VISIBLE);
        }
        Button allow = (Button) findViewById(R.id.allow_button);
        Button allowOneTime = (Button) findViewById(R.id.allow_one_time_button);
        Button deny = (Button) findViewById(R.id.deny_button);
        if (isOneTimeGroup(group)) {
            allow.setText(R.string.allow_foreground);
            allowOneTime.setText(R.string.allow_one_time);
            allowOneTime.setVisibility(View.VISIBLE);
        } else {
            allow.setText(R.string.allow);
            allowOneTime.setVisibility(View.GONE);
        }
        deny.setText(groupIsUserSet(group)
                ? R.string.deny_and_dont_ask_again : R.string.deny);
    }

    private void onPageAnswer(boolean allow, boolean fixDeny) {
        String group = pages.get(pageIndex);
        List<String> list = groupPermissions.get(group);
        for (int index = 0; index < permissions.length; index++) {
            String permission = permissions[index];
            if (!list.contains(permission)) {
                continue;
            }
            if (isAutoGranted(permission)) {
                results[index] = PackageManager.PERMISSION_GRANTED;
            } else if (isAutoDenied(permission)) {
                results[index] = PackageManager.PERMISSION_DENIED;
            } else {
                results[index] = allow
                        ? PackageManager.PERMISSION_GRANTED : PackageManager.PERMISSION_DENIED;
            }
        }
        if (!allow && fixDeny) {
            neverAskAgain = true;
        }
        if (pageIndex + 1 < pages.size()) {
            showPage(pageIndex + 1);
            return;
        }
        Log.i(TAG, (allow ? "allow" : "deny") + " names=" + names() + " results=" + describe(results)
                + " never_ask_again=" + neverAskAgain);
        answer(results, neverAskAgain);
    }

    /** The AOSP result shape plus the "don't ask again" flag. */
    private void answer(int[] results, boolean neverAskAgain) {
        Intent result = new Intent();
        result.putExtra(EXTRA_NAMES, permissions);
        result.putExtra(EXTRA_RESULTS, results);
        if (neverAskAgain) {
            result.putExtra(EXTRA_NEVER_ASK_AGAIN, true);
        }
        setResult(RESULT_OK, result);
        finish();
    }

    private int[] autoResults() {
        int[] results = new int[permissions.length];
        for (int i = 0; i < permissions.length; i++) {
            results[i] = isAutoDenied(permissions[i])
                    ? PackageManager.PERMISSION_DENIED
                    : PackageManager.PERMISSION_GRANTED;
        }
        return results;
    }

    private boolean anyAutoDenied() {
        for (String permission : permissions) {
            if (isAutoDenied(permission)) {
                return true;
            }
        }
        return false;
    }

    private boolean hasOpenQuestion() {
        for (String permission : permissions) {
            if (!isAutoGranted(permission) && !isAutoDenied(permission)) {
                return true;
            }
        }
        return false;
    }

    private boolean hasOpenQuestion(String group) {
        for (String permission : groupPermissions.get(group)) {
            if (!isAutoGranted(permission) && !isAutoDenied(permission)) {
                return true;
            }
        }
        return false;
    }

    private boolean isAutoGranted(String permission) {
        return contains(granted, permission);
    }

    private boolean isAutoDenied(String permission) {
        return contains(fixed, permission);
    }

    private boolean groupIsUserSet(String group) {
        for (String permission : groupPermissions.get(group)) {
            if (contains(userSet, permission)) {
                return true;
            }
        }
        return false;
    }

    private String autoSuffix(String permission) {
        if (isAutoGranted(permission)) {
            return " (already allowed)";
        }
        if (isAutoDenied(permission)) {
            return " (denied, don't ask again)";
        }
        return "";
    }

    private static boolean isOneTimeGroup(String group) {
        String name = shortGroup(group);
        return "CAMERA".equals(name) || "MICROPHONE".equals(name) || "LOCATION".equals(name);
    }

    private static String shortGroup(String group) {
        if (group == null) {
            return "";
        }
        return group.startsWith(GROUP_PREFIX) ? group.substring(GROUP_PREFIX.length()) : group;
    }

    private String titleForGroup(String group) {
        String name = shortGroup(group);
        int resource;
        if ("ACTIVITY_RECOGNITION".equals(name)) {
            resource = R.string.permgrouprequest_activityRecognition;
        } else if ("CALENDAR".equals(name)) {
            resource = R.string.permgrouprequest_calendar;
        } else if ("CALL_LOG".equals(name)) {
            resource = R.string.permgrouprequest_calllog;
        } else if ("CAMERA".equals(name)) {
            resource = R.string.permgrouprequest_camera;
        } else if ("CONTACTS".equals(name)) {
            resource = R.string.permgrouprequest_contacts;
        } else if ("LOCATION".equals(name)) {
            resource = hasFineLocation(group)
                    ? R.string.permgrouprequest_location
                    : R.string.permgrouprequest_coarselocation;
        } else if ("MICROPHONE".equals(name)) {
            resource = R.string.permgrouprequest_microphone;
        } else if ("NEARBY_DEVICES".equals(name)) {
            resource = R.string.permgrouprequest_nearby_devices;
        } else if ("NOTIFICATIONS".equals(name)) {
            resource = R.string.permgrouprequest_notifications;
        } else if ("PHONE".equals(name)) {
            resource = R.string.permgrouprequest_phone;
        } else if ("READ_MEDIA_AURAL".equals(name)) {
            resource = R.string.permgrouprequest_read_media_aural;
        } else if ("READ_MEDIA_VISUAL".equals(name)) {
            resource = R.string.permgrouprequest_read_media_visual;
        } else if ("SENSORS".equals(name)) {
            resource = R.string.permgrouprequest_sensors;
        } else if ("SMS".equals(name)) {
            resource = R.string.permgrouprequest_sms;
        } else if ("STORAGE".equals(name)) {
            resource = R.string.permgrouprequest_storage;
        } else {
            resource = 0;
        }
        if (resource != 0) {
            return getString(resource, appLabel);
        }
        String description = groupDescription(group);
        if (description != null && description.length() > 0) {
            return "Allow " + appLabel + " to " + description + "?";
        }
        return getString(R.string.request_title, appLabel);
    }

    private boolean hasFineLocation(String group) {
        List<String> list = groupPermissions.get(group);
        return list != null && list.contains(FINE_LOCATION);
    }

    private String groupDescription(String group) {
        try {
            PermissionGroupInfo info = getPackageManager().getPermissionGroupInfo(group, 0);
            CharSequence description = info.loadDescription(getPackageManager());
            if (description != null && description.length() > 0) {
                return description.toString();
            }
        } catch (Throwable ignored) {
            Log.i(TAG, "group description fallback for " + group + ": " + ignored);
        }
        return null;
    }

    private String appLabel(String packageName) {
        if (packageName == null || packageName.length() == 0) {
            return "this app";
        }
        try {
            ApplicationInfo info = getPackageManager().getApplicationInfo(packageName, 0);
            CharSequence label = getPackageManager().getApplicationLabel(info);
            if (label != null && label.length() > 0) {
                return label.toString();
            }
        } catch (Throwable ignored) {
            Log.i(TAG, "label fallback for " + packageName + ": " + ignored);
        }
        return packageName;
    }

    private String groupOf(String permission) {
        String cached = groupCache.get(permission);
        if (cached != null) {
            return cached;
        }
        String group = GROUP_PREFIX + "UNDEFINED";
        try {
            PermissionInfo info = getPackageManager().getPermissionInfo(permission, 0);
            if (info.group != null && info.group.length() > 0) {
                group = info.group;
            }
        } catch (Throwable ignored) {
            Log.i(TAG, "group fallback for " + permission + ": " + ignored);
        }
        groupCache.put(permission, group);
        return group;
    }

    /**
     * The permission's label, as AOSP's own `PermissionInfo.loadLabel` answers
     * it. SYSUI3B: `IPermissionManager.getPermissionInfo` now carries
     * `nonLocalizedLabel`, so `loadLabel` returns the text the platform declares
     * for the permission ("take pictures and videos" for CAMERA) with no
     * resource resolution.
     *
     * <p>The last-segment fallback is what a phone shows for a permission that
     * is not in the platform catalog and that the app did not declare: it is
     * kept, and logged, so an unknown permission is visible in the evidence
     * instead of being silently disguised as a real label.
     */
    private String label(String permission) {
        String group = groupOf(permission);
        try {
            PermissionInfo info = getPackageManager().getPermissionInfo(permission, 0);
            CharSequence label = info.loadLabel(getPackageManager());
            if (label != null && label.length() > 0) {
                Log.i(TAG, "permission " + permission + " label=" + label
                        + " group=" + groupLabel(info));
                return label.toString();
            }
        } catch (Throwable ignored) {
            Log.i(TAG, "label fallback for " + permission + ": " + ignored);
        }
        int dot = permission.lastIndexOf('.');
        return dot < 0 ? permission : permission.substring(dot + 1);
    }

    /** The `PermissionInfo.group` title from `getPermissionGroupInfo`. */
    private String groupLabel(PermissionInfo info) {
        String group = info.group;
        if (group == null || group.length() == 0) {
            return "none";
        }
        try {
            PermissionGroupInfo groupInfo = getPackageManager().getPermissionGroupInfo(group, 0);
            CharSequence label = groupInfo.loadLabel(getPackageManager());
            if (label != null && label.length() > 0) {
                return label.toString();
            }
        } catch (Throwable ignored) {
            Log.i(TAG, "group fallback for " + group + ": " + ignored);
        }
        return group;
    }

    private static boolean contains(String[] values, String value) {
        for (String item : values) {
            if (item != null && item.equals(value)) {
                return true;
            }
        }
        return false;
    }

    private static String[] strings(String[] values) {
        return values == null ? new String[0] : values;
    }

    private String names() {
        return join(permissions);
    }

    private static String join(String[] values) {
        StringBuilder text = new StringBuilder();
        for (int i = 0; i < values.length; i++) {
            if (i > 0) {
                text.append(',');
            }
            text.append(values[i]);
        }
        return text.toString();
    }

    private static String describe(int[] values) {
        StringBuilder text = new StringBuilder();
        for (int i = 0; i < values.length; i++) {
            if (i > 0) {
                text.append(',');
            }
            text.append(values[i] == PackageManager.PERMISSION_GRANTED ? "granted" : "denied");
        }
        return text.toString();
    }
}
