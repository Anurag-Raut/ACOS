package dev.acos.fixtures.coveredscreens;

import android.app.Activity;
import android.graphics.Color;
import android.os.Bundle;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private int dp(int value) {
        return Math.round(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value,
                getResources().getDisplayMetrics()));
    }

    private TextView label(String text, int sizeSp) {
        TextView view = new TextView(this);
        view.setText(text);
        view.setTextSize(TypedValue.COMPLEX_UNIT_SP, sizeSp);
        view.setTextColor(Color.WHITE);
        return view;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        String mode = getIntent().getStringExtra("mode");
        if (mode == null) mode = "covered";

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.rgb(16, 24, 32));

        LinearLayout base = new LinearLayout(this);
        base.setOrientation(LinearLayout.VERTICAL);
        base.setPadding(dp(24), dp(32), dp(24), dp(24));
        base.setBackgroundColor(Color.rgb(16, 24, 32));
        TextView baseTitle = label("Base screen", 24);
        baseTitle.setId(View.generateViewId());
        TextView baseText = label("Covered target", 20);
        baseText.setId(View.generateViewId());
        base.addView(baseTitle);
        base.addView(baseText);
        root.addView(base, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        TextView partial = label("Partial target", 20);
        partial.setId(View.generateViewId());
        FrameLayout.LayoutParams partialParams = new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.WRAP_CONTENT,
                Gravity.TOP);
        partialParams.setMargins(dp(24), dp(330), dp(24), 0);
        root.addView(partial, partialParams);

        if ("covered".equals(mode)) {
            FrameLayout cover = new FrameLayout(this);
            cover.setBackgroundColor(Color.rgb(32, 32, 32));
            TextView coverText = label("Opaque cover", 24);
            coverText.setGravity(Gravity.CENTER);
            cover.addView(coverText, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
            root.addView(cover, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        } else if ("translucent".equals(mode)) {
            View dim = new View(this);
            dim.setBackgroundColor(Color.argb(128, 0, 0, 0));
            root.addView(dim, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        } else if ("overlays".equals(mode)) {
            View dim = new View(this);
            dim.setBackgroundColor(Color.argb(128, 0, 0, 0));
            root.addView(dim, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
            FrameLayout sheet = new FrameLayout(this);
            sheet.setBackgroundColor(Color.rgb(32, 32, 32));
            sheet.setPadding(dp(24), dp(24), dp(24), dp(24));
            TextView sheetTitle = label("Partial sheet", 22);
            sheet.addView(sheetTitle);
            FrameLayout.LayoutParams sheetParams = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    dp(440),
                    Gravity.BOTTOM);
            root.addView(sheet, sheetParams);
        }
        setContentView(root);
    }
}
