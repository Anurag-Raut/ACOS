package dev.acos.fixtures.coveredscreens;

import android.app.Activity;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.RectF;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.os.Bundle;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.SurfaceView;
import android.view.View;
import android.view.animation.AlphaAnimation;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    static final class RoundedOpaqueDrawable extends Drawable {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final float radius;

        RoundedOpaqueDrawable(int color, float radius) {
            paint.setColor(color);
            this.radius = radius;
        }

        @Override
        public void draw(Canvas canvas) {
            canvas.drawRoundRect(new RectF(getBounds()), radius, radius, paint);
        }

        @Override
        public void setAlpha(int alpha) {
            paint.setAlpha(alpha);
        }

        @Override
        public void setColorFilter(ColorFilter colorFilter) {
            paint.setColorFilter(colorFilter);
        }

        @Override
        public int getOpacity() {
            return PixelFormat.OPAQUE;
        }
    }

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
        boolean cornerMode = "rounded-card".equals(mode) || "clip-parent".equals(mode)
                || "surface".equals(mode) || "alpha-animation".equals(mode);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.rgb(16, 24, 32));

        LinearLayout base = new LinearLayout(this);
        base.setOrientation(LinearLayout.VERTICAL);
        base.setPadding(dp(24), dp(32), dp(24), dp(24));
        base.setBackgroundColor(Color.rgb(16, 24, 32));
        base.addView(label("Base screen", 24));
        base.addView(label("Covered target", 20));
        base.addView(label("Close", 20));
        root.addView(base, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        if (cornerMode) {
            TextView corner = label("Corner target", 20);
            FrameLayout.LayoutParams cornerParams = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP | Gravity.LEFT);
            root.addView(corner, cornerParams);
        } else {
            TextView partial = label("Partial target", 20);
            FrameLayout.LayoutParams partialParams = new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    Gravity.TOP);
            partialParams.setMargins(dp(24), dp(330), dp(24), 0);
            root.addView(partial, partialParams);
        }

        if ("covered".equals(mode) || "stacked".equals(mode)) {
            FrameLayout cover = new FrameLayout(this);
            cover.setBackgroundColor(Color.rgb(32, 32, 32));
            TextView coverText = label("Opaque cover", 24);
            coverText.setGravity(Gravity.CENTER);
            cover.addView(coverText, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
            if ("stacked".equals(mode)) {
                TextView close = label("Close", 20);
                close.setGravity(Gravity.CENTER);
                cover.addView(close, new FrameLayout.LayoutParams(
                        FrameLayout.LayoutParams.MATCH_PARENT,
                        FrameLayout.LayoutParams.MATCH_PARENT));
            }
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
            sheet.addView(label("Partial sheet", 22));
            root.addView(sheet, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    dp(440),
                    Gravity.BOTTOM));
        } else if ("rounded-card".equals(mode)) {
            FrameLayout card = new FrameLayout(this);
            card.setBackground(new RoundedOpaqueDrawable(Color.rgb(32, 32, 32), dp(2000)));
            TextView cardText = label("Rounded card", 24);
            cardText.setGravity(Gravity.CENTER);
            card.addView(cardText, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
            root.addView(card, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        } else if ("clip-parent".equals(mode)) {
            FrameLayout wrapper = new FrameLayout(this);
            GradientDrawable shape = new GradientDrawable();
            shape.setColor(Color.rgb(32, 32, 32));
            shape.setCornerRadius(dp(300));
            wrapper.setBackground(shape);
            wrapper.setClipToOutline(true);
            View fill = new View(this);
            fill.setBackgroundColor(Color.rgb(32, 32, 32));
            wrapper.addView(fill, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
            root.addView(wrapper, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        } else if ("alpha-animation".equals(mode)) {
            FrameLayout cover = new FrameLayout(this);
            cover.setBackgroundColor(Color.rgb(32, 32, 32));
            AlphaAnimation animation = new AlphaAnimation(0.35f, 0.35f);
            animation.setDuration(60000);
            animation.setRepeatCount(AlphaAnimation.INFINITE);
            animation.setFillAfter(true);
            cover.startAnimation(animation);
            root.addView(cover, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        } else if ("surface".equals(mode)) {
            SurfaceView surface = new SurfaceView(this);
            surface.setBackgroundColor(Color.rgb(32, 32, 32));
            root.addView(surface, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT));
        }
        setContentView(root);
    }
}
