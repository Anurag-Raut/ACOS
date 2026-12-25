package dev.acos.fixtures.textinput;

import android.app.Activity;
import android.app.Dialog;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.ViewTreeObserver;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

/**
 * Shared IME visibility and dialog-positioning probe for text-input.
 */
public abstract class ImeProbeActivity extends Activity {
    static final String TAG = "AcosImeVis";
    static final String ACTION_PROBE = "dev.acos.fixtures.textinput.ACTION_IME_VISIBILITY_PROBE";

    private TextView statusView;
    private String lastLogged = "";

    abstract String phaseName();

    abstract boolean wantsEditor();

    abstract Class<?> nextActivity();

    boolean opensDialogOnNext() {
        return false;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.ime_probe);
        statusView = (TextView) findViewById(R.id.ime_status);
        EditText edit = (EditText) findViewById(R.id.ime_edit);
        if (wantsEditor()) {
            edit.requestFocus();
        } else {
            edit.setVisibility(View.GONE);
        }

        final View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View v, WindowInsets insets) {
                WindowInsets applied = v.onApplyWindowInsets(insets);
                reportInsets(applied);
                return applied;
            }
        });
        decor.post(new Runnable() {
            @Override
            public void run() {
                reportInsets(decor.getRootWindowInsets());
            }
        });

        Button next = (Button) findViewById(R.id.ime_next);
        final Class<?> target = nextActivity();
        if (opensDialogOnNext()) {
            next.setOnClickListener(new View.OnClickListener() {
                @Override
                public void onClick(View v) {
                    showEditorDialog();
                }
            });
        } else if (target != null) {
            next.setOnClickListener(new View.OnClickListener() {
                @Override
                public void onClick(View v) {
                    startActivity(new Intent(ImeProbeActivity.this, target));
                }
            });
        } else {
            next.setVisibility(View.GONE);
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus) {
            reportInsets(getWindow().getDecorView().getRootWindowInsets());
        }
    }

    private void reportInsets(WindowInsets insets) {
        boolean visible = insets != null && insets.isVisible(WindowInsets.Type.ime());
        int bottom = insets == null ? 0 : insets.getInsets(WindowInsets.Type.ime()).bottom;
        String line = "phase=" + phaseName() + " ime=" + visible + " bottom=" + bottom;
        statusView.setText(line);
        if (!line.equals(lastLogged)) {
            lastLogged = line;
            Log.i(TAG, line);
        }
    }

    private void showEditorDialog() {
        final Dialog dialog = new Dialog(this);
        dialog.requestWindowFeature(Window.FEATURE_NO_TITLE);

        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setPadding(24, 24, 24, 24);

        final TextView dialogStatus = new TextView(this);
        dialogStatus.setId(android.R.id.message);
        dialogStatus.setTextSize(16f);
        box.addView(dialogStatus);

        EditText dialogInput = new EditText(this);
        dialogInput.setId(android.R.id.edit);
        dialogInput.setHint("Dialog input");
        box.addView(dialogInput);

        dialog.setContentView(box);
        Window win = dialog.getWindow();
        if (win != null) {
            win.setGravity(Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL);
            win.setLayout(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT);
            win.setSoftInputMode(
                    WindowManager.LayoutParams.SOFT_INPUT_STATE_HIDDEN
                            | WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        }
        dialog.show();

        if (win == null) {
            return;
        }
        final View decor = win.getDecorView();
        final int[] baselineBottom = new int[] { -1 };
        final String[] lastDialogLine = new String[] { "" };
        final Runnable updateDialog = new Runnable() {
            @Override
            public void run() {
                WindowInsets insets = decor.getRootWindowInsets();
                boolean imeVisible = insets != null && insets.isVisible(WindowInsets.Type.ime());
                int[] loc = new int[2];
                decor.getLocationOnScreen(loc);
                int bottom = loc[1] + decor.getHeight();
                if (!imeVisible && bottom > 0 && baselineBottom[0] < 0) {
                    baselineBottom[0] = bottom;
                }
                boolean moved = imeVisible && baselineBottom[0] > 0 && bottom < baselineBottom[0];
                String line = "phase=dialog ime=" + imeVisible
                        + " bottom=" + bottom
                        + " moved=" + moved;
                dialogStatus.setText(line);
                if (!line.equals(lastDialogLine[0])) {
                    lastDialogLine[0] = line;
                    Log.i(TAG, line);
                }
            }
        };
        decor.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View v, WindowInsets insets) {
                WindowInsets applied = v.onApplyWindowInsets(insets);
                v.post(updateDialog);
                return applied;
            }
        });
        decor.getViewTreeObserver().addOnGlobalLayoutListener(
                new ViewTreeObserver.OnGlobalLayoutListener() {
                    @Override
                    public void onGlobalLayout() {
                        updateDialog.run();
                    }
                });
        decor.post(updateDialog);
    }
}
