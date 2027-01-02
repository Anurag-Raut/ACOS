package dev.acos.fixtures.textinput;

import android.app.Activity;
import android.graphics.Rect;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.view.ViewTreeObserver;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;

public abstract class KeyboardModeActivity extends Activity {
    static final String TAG = "AcosKeyboard";
    static final String ACTION_RESIZE = "dev.acos.fixtures.textinput.ACTION_KEYBOARD_RESIZE";
    static final String ACTION_PAN = "dev.acos.fixtures.textinput.ACTION_KEYBOARD_PAN";
    static final String ACTION_NOTHING = "dev.acos.fixtures.textinput.ACTION_KEYBOARD_NOTHING";

    private TextView statusView;
    private EditText field;
    private Button button;
    private int baseFieldTop = -1;
    private int baseFieldLayoutTop = -1;
    private int baseButtonTop = -1;
    private int baseDecorHeight = -1;
    private int baseVisibleBottom = -1;
    private int clicks = 0;
    private String lastLine = "";

    abstract String modeName();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.keyboard_mode);
        statusView = (TextView) findViewById(R.id.kb_status);
        field = (EditText) findViewById(R.id.kb_field);
        button = (Button) findViewById(R.id.kb_button);
        button.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                clicks++;
                Log.i(TAG, "button_click mode=" + modeName() + " clicks=" + clicks);
                update();
            }
        });
        final View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener(new View.OnApplyWindowInsetsListener() {
            @Override
            public WindowInsets onApplyWindowInsets(View v, WindowInsets insets) {
                WindowInsets applied = v.onApplyWindowInsets(insets);
                decor.post(new Runnable() {
                    @Override
                    public void run() {
                        update();
                    }
                });
                return applied;
            }
        });
        decor.getViewTreeObserver().addOnGlobalLayoutListener(
                new ViewTreeObserver.OnGlobalLayoutListener() {
                    @Override
                    public void onGlobalLayout() {
                        update();
                    }
                });
        decor.post(new Runnable() {
            @Override
            public void run() {
                update();
            }
        });
    }

    private void update() {
        WindowInsets insets = getWindow().getDecorView().getRootWindowInsets();
        boolean ime = insets != null && insets.isVisible(WindowInsets.Type.ime());
        int imeBottom = insets == null ? 0 : insets.getInsets(WindowInsets.Type.ime()).bottom;
        int[] fieldLoc = new int[2];
        int[] buttonLoc = new int[2];
        int[] decorLoc = new int[2];
        field.getLocationOnScreen(fieldLoc);
        button.getLocationOnScreen(buttonLoc);
        getWindow().getDecorView().getLocationOnScreen(decorLoc);
        if (!ime && fieldLoc[1] > 0 && baseFieldTop < 0) {
            baseFieldTop = fieldLoc[1];
            baseFieldLayoutTop = field.getTop();
            baseButtonTop = buttonLoc[1];
            baseDecorHeight = getWindow().getDecorView().getHeight();
        }
        if (!ime && baseVisibleBottom < 0) {
            Rect baseVisible = new Rect();
            getWindow().getDecorView().getWindowVisibleDisplayFrame(baseVisible);
            baseVisibleBottom = baseVisible.bottom;
        }
        Rect visible = new Rect();
        getWindow().getDecorView().getWindowVisibleDisplayFrame(visible);
        int buttonBottom = buttonLoc[1] + button.getHeight();
        boolean fieldMoved = baseFieldTop >= 0 && fieldLoc[1] != baseFieldTop;
        boolean buttonMoved = baseButtonTop >= 0 && buttonLoc[1] != baseButtonTop;
        boolean decorResized = baseDecorHeight >= 0
                && getWindow().getDecorView().getHeight() != baseDecorHeight;
        boolean panMoved = ime && baseVisibleBottom > 0 && baseFieldLayoutTop >= 0
                && field.getTop() == baseFieldLayoutTop
                && visible.bottom < baseVisibleBottom;
        int screenHeight = getWindowManager().getMaximumWindowMetrics().getBounds().height();
        int imeTop = Math.min(visible.bottom, screenHeight - imeBottom);
        boolean covered = ime && buttonBottom > imeTop;
        String line = "mode=" + modeName()
                + " ime=" + ime
                + " ime_bottom=" + imeBottom
                + " field_y=" + fieldLoc[1]
                + " field_moved=" + fieldMoved
                + " button_y=" + buttonLoc[1]
                + " button_moved=" + buttonMoved
                + " decor_y=" + decorLoc[1]
                + " decor_resized=" + decorResized
                + " pan_moved=" + panMoved
                + " visible_bottom=" + visible.bottom
                + " ime_top=" + imeTop
                + " covered=" + covered
                + " clicks=" + clicks;
        statusView.setText(line);
        if (!line.equals(lastLine)) {
            lastLine = line;
            Log.i(TAG, line);
        }
    }
}
