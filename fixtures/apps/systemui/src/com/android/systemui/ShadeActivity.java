package com.android.systemui;

import android.app.Activity;
import android.app.Notification;
import android.app.RemoteInput;
import android.content.Intent;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Log;
import android.view.Gravity;
import android.view.MotionEvent;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.RemoteViews;
import android.widget.TextView;

/**
 * SYSUI3: the notification shade, as the guest system app the notification
 * layer's {@code open_shade} control op starts.
 *
 * <p>Each posted notification travels as its full {@code Notification} payload
 * ({@code acos.shade.notification.<i>}). The shade rebuilds the stock content
 * view with {@link Notification.Builder#recoverBuilder} and
 * {@code createBigContentView()}/{@code createContentView()} and applies the
 * resulting {@link RemoteViews}. Stable ids ({@code shade_row_<i>},
 * {@code shade_action_<i>_<j>}, {@code shade_reply_input_<i>},
 * {@code shade_reply_send_<i>}) make every row and action addressable from the
 * served tree. The result intent names the operation the host applies
 * ({@code tap}, {@code action}, {@code reply}, {@code dismiss},
 * {@code clear_all}).
 */
public class ShadeActivity extends Activity {
    private static final String TAG = "AcosSystemUI";

    public static final String EXTRA_KEYS = "acos.shade.keys";
    public static final String EXTRA_TITLES = "acos.shade.titles";
    public static final String EXTRA_TEXTS = "acos.shade.texts";
    public static final String EXTRA_ACTIONS = "acos.shade.actions";
    public static final String EXTRA_NOTIFICATION_PREFIX = "acos.shade.notification.";
    public static final String EXTRA_TAPPED = "acos.shade.tapped";
    public static final String EXTRA_ACTION = "acos.shade.action";
    public static final String EXTRA_OP = "acos.shade.op";
    public static final String EXTRA_REPLY_KEY = "acos.shade.reply_key";
    public static final String EXTRA_REPLY_TEXT = "acos.shade.reply_text";
    public static final String EXTRA_HEADS_UP = "acos.shade.heads_up";
    public static final String EXTRA_HEADS_UP_STICKY = "acos.shade.heads_up_sticky";

    private static final int MAX_ROWS = 12;
    private static final int MAX_ACTIONS = 4;
    private static final int SWIPE_DISTANCE_PX = 120;
    private static final int CLOSE_SWIPE_DISTANCE_PX = 120;
    private static final int TOUCH_ACCEPTANCE_DELAY_MS = 700;
    private static final int HEADS_UP_DECAY_MS = 5000;
    private static final int MINIMUM_DISPLAY_TIME_MS = 2000;
    private static final int HEADS_UP_CONTENT_FLAGS = AccessibilityManager.FLAG_CONTENT_CONTROLS
            | AccessibilityManager.FLAG_CONTENT_ICONS
            | AccessibilityManager.FLAG_CONTENT_TEXT;

    private static final int[] ROW_IDS = {
            R.id.shade_row_0, R.id.shade_row_1, R.id.shade_row_2, R.id.shade_row_3,
            R.id.shade_row_4, R.id.shade_row_5, R.id.shade_row_6, R.id.shade_row_7,
            R.id.shade_row_8, R.id.shade_row_9, R.id.shade_row_10, R.id.shade_row_11
    };
    private static final int[][] ACTION_IDS = {
            {R.id.shade_action_0_0, R.id.shade_action_0_1, R.id.shade_action_0_2, R.id.shade_action_0_3},
            {R.id.shade_action_1_0, R.id.shade_action_1_1, R.id.shade_action_1_2, R.id.shade_action_1_3},
            {R.id.shade_action_2_0, R.id.shade_action_2_1, R.id.shade_action_2_2, R.id.shade_action_2_3},
            {R.id.shade_action_3_0, R.id.shade_action_3_1, R.id.shade_action_3_2, R.id.shade_action_3_3},
            {R.id.shade_action_4_0, R.id.shade_action_4_1, R.id.shade_action_4_2, R.id.shade_action_4_3},
            {R.id.shade_action_5_0, R.id.shade_action_5_1, R.id.shade_action_5_2, R.id.shade_action_5_3},
            {R.id.shade_action_6_0, R.id.shade_action_6_1, R.id.shade_action_6_2, R.id.shade_action_6_3},
            {R.id.shade_action_7_0, R.id.shade_action_7_1, R.id.shade_action_7_2, R.id.shade_action_7_3},
            {R.id.shade_action_8_0, R.id.shade_action_8_1, R.id.shade_action_8_2, R.id.shade_action_8_3},
            {R.id.shade_action_9_0, R.id.shade_action_9_1, R.id.shade_action_9_2, R.id.shade_action_9_3},
            {R.id.shade_action_10_0, R.id.shade_action_10_1, R.id.shade_action_10_2, R.id.shade_action_10_3},
            {R.id.shade_action_11_0, R.id.shade_action_11_1, R.id.shade_action_11_2, R.id.shade_action_11_3}
    };
    private static final int[] REPLY_INPUT_IDS = {
            R.id.shade_reply_input_0, R.id.shade_reply_input_1, R.id.shade_reply_input_2,
            R.id.shade_reply_input_3, R.id.shade_reply_input_4, R.id.shade_reply_input_5,
            R.id.shade_reply_input_6, R.id.shade_reply_input_7, R.id.shade_reply_input_8,
            R.id.shade_reply_input_9, R.id.shade_reply_input_10, R.id.shade_reply_input_11
    };
    private static final int[] REPLY_SEND_IDS = {
            R.id.shade_reply_send_0, R.id.shade_reply_send_1, R.id.shade_reply_send_2,
            R.id.shade_reply_send_3, R.id.shade_reply_send_4, R.id.shade_reply_send_5,
            R.id.shade_reply_send_6, R.id.shade_reply_send_7, R.id.shade_reply_send_8,
            R.id.shade_reply_send_9, R.id.shade_reply_send_10, R.id.shade_reply_send_11
    };

    private String[] keys = new String[0];
    private boolean closing;
    private float closeDownX;
    private float closeDownY;
    private boolean closeSwipeCandidate;
    private boolean headsUp;
    private boolean headsUpSticky;
    private String headsUpKey = "";
    private long headsUpPostTime;
    private long headsUpFinishTime;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final Runnable hideRunnable = () -> hideHeadsUp("timeout");

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        applyIntent(getIntent());
        if (headsUp) {
            configureHeadsUpWindow();
        }
        Log.i(TAG, (headsUp ? "heads-up created rows=" : "shade created rows=")
                + keys.length + " keys=" + join(keys));
        render();
        if (headsUp) {
            scheduleHeadsUpTimer();
        }
    }

    @Override
    public void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handler.removeCallbacks(hideRunnable);
        closing = false;
        applyIntent(intent);
        if (headsUp) {
            configureHeadsUpWindow();
        }
        Log.i(TAG, (headsUp ? "heads-up replaced rows=" : "shade replaced rows=")
                + keys.length + " keys=" + join(keys));
        render();
        if (headsUp) {
            scheduleHeadsUpTimer();
        }
    }

    @Override
    protected void onDestroy() {
        handler.removeCallbacks(hideRunnable);
        super.onDestroy();
    }

    private void applyIntent(Intent launch) {
        keys = strings(launch.getStringArrayExtra(EXTRA_KEYS));
        headsUp = launch.getBooleanExtra(EXTRA_HEADS_UP, false);
        headsUpSticky = launch.getBooleanExtra(EXTRA_HEADS_UP_STICKY, false);
        headsUpKey = keys.length > 0 ? keys[0] : "";
    }

    private void configureHeadsUpWindow() {
        Window window = getWindow();
        WindowManager.LayoutParams lp = window.getAttributes();
        lp.flags |= WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL;
        lp.gravity = Gravity.TOP;
        lp.width = WindowManager.LayoutParams.MATCH_PARENT;
        lp.height = WindowManager.LayoutParams.WRAP_CONTENT;
        window.setAttributes(lp);
        window.setLayout(WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.WRAP_CONTENT);
    }

    private void scheduleHeadsUpTimer() {
        handler.removeCallbacks(hideRunnable);
        if (!headsUp) {
            return;
        }
        long now = SystemClock.uptimeMillis();
        headsUpPostTime = now + TOUCH_ACCEPTANCE_DELAY_MS;
        if (headsUpSticky) {
            Log.i(TAG, "heads-up sticky key=" + headsUpKey);
            return;
        }
        int recommended = HEADS_UP_DECAY_MS;
        try {
            AccessibilityManager manager =
                    (AccessibilityManager) getSystemService(ACCESSIBILITY_SERVICE);
            if (manager != null) {
                recommended = manager.getRecommendedTimeoutMillis(
                        HEADS_UP_DECAY_MS, HEADS_UP_CONTENT_FLAGS);
            }
        } catch (Throwable error) {
            Log.i(TAG, "heads-up timeout read failed " + error);
        }
        long duration = Math.max(HEADS_UP_DECAY_MS, recommended);
        headsUpFinishTime = headsUpPostTime + duration;
        long delay = Math.max(headsUpFinishTime - now, MINIMUM_DISPLAY_TIME_MS);
        Log.i(TAG, "heads-up timer key=" + headsUpKey + " delay=" + delay);
        handler.postDelayed(hideRunnable, delay);
    }

    private boolean headsUpSwallowsTap(String key, int action) {
        if (!headsUp || SystemClock.uptimeMillis() >= headsUpPostTime) {
            return false;
        }
        Log.i(TAG, "swallowed key=" + key + " action=" + action);
        return true;
    }

    private void render() {
        Intent launch = getIntent();
        String[] titles = strings(launch.getStringArrayExtra(EXTRA_TITLES));
        String[] texts = strings(launch.getStringArrayExtra(EXTRA_TEXTS));
        String[] actions = strings(launch.getStringArrayExtra(EXTRA_ACTIONS));
        setContentView(headsUp ? R.layout.heads_up : R.layout.shade);
        View root = findViewById(R.id.shade_root);
        View scrim = findViewById(R.id.shade_scrim);
        View clearAll = findViewById(R.id.shade_clear_all);
        View rowsContainer = findViewById(R.id.shade_rows);
        root.setOnClickListener(v -> closeFromOutside());
        if (scrim != null) {
            scrim.setOnClickListener(v -> closeFromOutside());
        }
        rowsContainer.setClickable(true);
        rowsContainer.setOnClickListener(v -> closeFromOutside());
        if (keys.length == 0) {
            View empty = findViewById(R.id.shade_empty);
            if (empty != null) {
                empty.setVisibility(View.VISIBLE);
            }
            if (clearAll != null) {
                clearAll.setVisibility(View.GONE);
            }
            if (headsUp) {
                hideHeadsUp("empty");
            } else {
                close("empty");
            }
            return;
        }
        if (clearAll != null) {
            clearAll.setOnClickListener(v -> onClearAll());
        }
        LinearLayout rows = (LinearLayout) rowsContainer;
        for (int i = 0; i < keys.length && i < MAX_ROWS; i++) {
            rows.addView(buildRow(i, keys[i], at(titles, i), at(texts, i), at(actions, i)));
        }
    }

    private void closeFromOutside() {
        if (headsUp) {
            hideHeadsUp("outside");
        } else {
            close("outside");
        }
    }

    @Override
    public void onBackPressed() {
        if (headsUp) {
            hideHeadsUp("back");
        } else {
            close("back");
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        switch (event.getActionMasked()) {
            case MotionEvent.ACTION_DOWN:
                closeDownX = event.getRawX();
                closeDownY = event.getRawY();
                closeSwipeCandidate = !insideScroll(closeDownX, closeDownY) || !scrollCanScrollDown();
                break;
            case MotionEvent.ACTION_UP:
                if (closeSwipeCandidate) {
                    float dx = event.getRawX() - closeDownX;
                    float dy = event.getRawY() - closeDownY;
                    if (-dy >= CLOSE_SWIPE_DISTANCE_PX && Math.abs(dy) > Math.abs(dx)) {
                        closeSwipeCandidate = false;
                        if (headsUp) {
                            hideHeadsUp("swipe_up");
                        } else {
                            close("swipe_up");
                        }
                        return true;
                    }
                }
                closeSwipeCandidate = false;
                break;
            case MotionEvent.ACTION_CANCEL:
                closeSwipeCandidate = false;
                break;
            default:
                break;
        }
        return super.dispatchTouchEvent(event);
    }

    private boolean insideScroll(float x, float y) {
        View scroll = findViewById(R.id.shade_scroll);
        if (scroll == null) {
            return false;
        }
        int[] location = new int[2];
        scroll.getLocationOnScreen(location);
        return x >= location[0] && x < location[0] + scroll.getWidth()
                && y >= location[1] && y < location[1] + scroll.getHeight();
    }

    private boolean scrollCanScrollDown() {
        View scroll = findViewById(R.id.shade_scroll);
        return scroll != null && scroll.canScrollVertically(1);
    }

    private void close(String reason) {
        if (closing) {
            return;
        }
        closing = true;
        handler.removeCallbacks(hideRunnable);
        Log.i(TAG, "closed reason=" + reason);
        finish();
    }

    private void hideHeadsUp(String reason) {
        if (closing) {
            return;
        }
        closing = true;
        handler.removeCallbacks(hideRunnable);
        Log.i(TAG, "closed reason=" + reason + " heads_up=" + headsUpKey);
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "heads_up_hidden");
        result.putExtra(EXTRA_TAPPED, headsUpKey);
        setResult(RESULT_OK, result);
        finish();
    }

    /** Build one row: apply the stock content view, bind action ids and swipe/tap handling. */
    private View buildRow(int index, String key, String title, String text, String actionsText) {
        View row = getLayoutInflater().inflate(R.layout.shade_row, (ViewGroup) findViewById(R.id.shade_rows), false);
        row.setId(ROW_IDS[index]);
        ViewGroup contentParent = row.findViewById(R.id.shade_row_content);
        Notification notification = null;
        Intent launch = getIntent();
        Bundle extras = launch.getExtras();
        Object raw = extras == null ? null : extras.get(EXTRA_NOTIFICATION_PREFIX + index);
        if (raw instanceof Notification) {
            notification = (Notification) raw;
        }
        boolean locked = notification != null
                && ((notification.flags & Notification.FLAG_ONGOING_EVENT) != 0
                || (notification.flags & Notification.FLAG_FOREGROUND_SERVICE) != 0);
        Runnable replyUi = bindContent(index, key, notification, title, text, actionsText, contentParent, locked);
        if (replyUi != null) {
            replyUi.run();
        }
        return row;
    }

    /** Apply the stock RemoteViews and wire action buttons, reply UI and touch handling. */
    private Runnable bindContent(int index, String key, Notification notification,
            String title, String text, String actionsText, ViewGroup contentParent, boolean locked) {
        if (notification == null) {
            TextView fallback = new TextView(this);
            fallback.setText(rowText(title, text, actionsText));
            contentParent.addView(fallback);
            bindTouch(contentParent, key, locked);
            return null;
        }
        Notification.Builder builder = Notification.Builder.recoverBuilder(this, notification);
        RemoteViews rv;
        if (notification.bigContentView != null) {
            rv = builder.createBigContentView();
        } else if (notification.contentView != null) {
            rv = builder.createContentView();
        } else {
            rv = builder.createBigContentView();
            if (rv == null) {
                rv = builder.createContentView();
            }
        }
        if (rv == null) {
            rv = builder.createContentView();
        }
        final View content = rv.apply(this, contentParent);
        contentParent.addView(content);

        boolean[] used = new boolean[MAX_ACTIONS];
        Notification.Action[] actions = notification.actions;
        Runnable replyUi = null;
        if (actions != null) {
            for (int j = 0; j < actions.length && j < MAX_ACTIONS; j++) {
                Notification.Action action = actions[j];
                final int actionIndex = j;
                View button = findActionView(content, action.title, used);
                if (button != null) {
                    bindAction(button, ACTION_IDS[index][j], key, actionIndex);
                }
                RemoteInput[] inputs = action.getRemoteInputs();
                if (inputs != null && inputs.length > 0 && replyUi == null) {
                    final RemoteInput input = inputs[0];
                    final int replyAction = j;
                    replyUi = () -> showReplyUi(index, key, replyAction, input, (ViewGroup) contentParent.getParent());
                }
            }
        }
        bindTouch(content, key, locked);
        if (contentParent.getParent() instanceof View) {
            bindTouch((View) contentParent.getParent(), key, locked);
        }
        return replyUi;
    }

    /** Install the swipe/tap listener on a row view. */
    private void bindTouch(View view, final String key, final boolean locked) {
        view.setOnTouchListener(new SwipeTouch(key, locked));
        view.setClickable(true);
    }

    /** Inline reply UI: the first RemoteInput of an action gets an EditText + Send button. */
    private void showReplyUi(int index, String key, int actionIndex, RemoteInput input, ViewGroup row) {
        View box = row.findViewById(R.id.shade_reply_box);
        EditText inputView = row.findViewById(R.id.shade_reply_input);
        Button send = row.findViewById(R.id.shade_reply_send);
        inputView.setId(REPLY_INPUT_IDS[index]);
        send.setId(REPLY_SEND_IDS[index]);
        CharSequence label = input.getLabel();
        if (label != null && label.length() > 0) {
            inputView.setHint(label);
        }
        box.setVisibility(View.VISIBLE);
        final String resultKey = input.getResultKey();
        send.setOnClickListener(v -> onReply(key, actionIndex, resultKey, inputView.getText().toString()));
    }

    /** Give the stock action button a shade-owned id and click result through a systemui wrapper. */
    private void bindAction(View button, int id, String key, int actionIndex) {
        ViewGroup parent = (ViewGroup) button.getParent();
        if (parent == null) {
            button.setId(id);
            button.setOnClickListener(v -> onAction(key, actionIndex));
            return;
        }
        int at = parent.indexOfChild(button);
        ViewGroup.LayoutParams lp = button.getLayoutParams();
        FrameLayout wrapper = new FrameLayout(this);
        wrapper.setId(id);
        wrapper.setClickable(true);
        wrapper.setOnClickListener(v -> onAction(key, actionIndex));
        parent.removeViewAt(at);
        parent.addView(wrapper, at, lp);
        button.setLayoutParams(new FrameLayout.LayoutParams(lp.width, lp.height));
        button.setId(View.NO_ID);
        button.setOnClickListener(v -> onAction(key, actionIndex));
        wrapper.addView(button);
    }

    /** The stock action button whose content description is the action title, not yet claimed. */
    private static View findActionView(View root, CharSequence title, boolean[] used) {
        if (root == null || title == null) return null;
        String wanted = title.toString();
        View found = findActionViewRecursive(root, wanted, used);
        if (found != null) {
            return found;
        }
        return null;
    }

    private static View findActionViewRecursive(View view, String title, boolean[] used) {
        CharSequence cd = view.getContentDescription();
        if (cd != null && title.equals(cd.toString()) && view.isClickable()) {
            for (int i = 0; i < used.length; i++) {
                if (!used[i]) {
                    used[i] = true;
                    return view;
                }
            }
        }
        if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                View found = findActionViewRecursive(group.getChildAt(i), title, used);
                if (found != null) return found;
            }
        }
        return null;
    }

    /** Tap or horizontal swipe on a row: tap fires content; swipe dismisses unless locked. */
    private final class SwipeTouch implements View.OnTouchListener {
        private final String key;
        private final boolean locked;
        private float downX;
        private float downY;

        SwipeTouch(String key, boolean locked) {
            this.key = key;
            this.locked = locked;
        }

        @Override
        public boolean onTouch(View view, MotionEvent event) {
            switch (event.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    downX = event.getX();
                    downY = event.getY();
                    return true;
                case MotionEvent.ACTION_MOVE:
                    return true;
                case MotionEvent.ACTION_UP:
                    float dx = event.getX() - downX;
                    float dy = event.getY() - downY;
                    if (Math.abs(dx) > SWIPE_DISTANCE_PX && Math.abs(dx) > Math.abs(dy)) {
                        onDismiss(key, locked);
                    } else if (Math.abs(dx) < 40 && Math.abs(dy) < 40) {
                        onRow(key);
                    }
                    return true;
                case MotionEvent.ACTION_CANCEL:
                    return true;
                default:
                    return false;
            }
        }
    }

    private void onRow(String key) {
        if (headsUpSwallowsTap(key, -1)) {
            return;
        }
        Log.i(TAG, "tapped key=" + key + " action=-1");
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "tap");
        result.putExtra(EXTRA_TAPPED, key);
        result.putExtra(EXTRA_ACTION, -1);
        finishWith(result);
    }

    private void onAction(String key, int action) {
        if (headsUpSwallowsTap(key, action)) {
            return;
        }
        Log.i(TAG, "tapped key=" + key + " action=" + action);
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "action");
        result.putExtra(EXTRA_TAPPED, key);
        result.putExtra(EXTRA_ACTION, action);
        finishWith(result);
    }

    private void onReply(String key, int action, String resultKey, String text) {
        Log.i(TAG, "reply key=" + key + " action=" + action + " text=" + text);
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "reply");
        result.putExtra(EXTRA_TAPPED, key);
        result.putExtra(EXTRA_ACTION, action);
        result.putExtra(EXTRA_REPLY_KEY, resultKey);
        result.putExtra(EXTRA_REPLY_TEXT, text);
        finishWith(result);
    }

    private void onDismiss(String key, boolean locked) {
        if (locked) {
            Log.i(TAG, "dismiss refused key=" + key + " reason=ongoing");
            return;
        }
        Log.i(TAG, "dismissed key=" + key);
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "dismiss");
        result.putExtra(EXTRA_TAPPED, key);
        finishWith(result);
    }

    private void onClearAll() {
        Log.i(TAG, "clear_all");
        Intent result = new Intent();
        result.putExtra(EXTRA_OP, "clear_all");
        finishWith(result);
    }

    private void finishWith(Intent result) {
        closing = true;
        handler.removeCallbacks(hideRunnable);
        setResult(RESULT_OK, result);
        finish();
    }

    private static String rowText(String title, String text, String actions) {
        StringBuilder row = new StringBuilder(title);
        if (text.length() > 0) {
            if (row.length() > 0) row.append(" — ");
            row.append(text);
        }
        if (actions.length() > 0) {
            if (row.length() > 0) row.append(" · ");
            row.append(actions);
        }
        return row.toString();
    }

    private static String at(String[] values, int index) {
        return index < values.length && values[index] != null ? values[index] : "";
    }

    private static String[] strings(String[] values) {
        return values == null ? new String[0] : values;
    }

    private static String join(String[] values) {
        StringBuilder text = new StringBuilder();
        for (int i = 0; i < values.length; i++) {
            if (i > 0) text.append(',');
            text.append(values[i]);
        }
        return text.toString();
    }
}
