package dev.acos.fixtures.rendernode;

import android.animation.Animator;
import android.animation.AnimatorListenerAdapter;
import android.app.Activity;
import android.app.AlertDialog;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.RenderEffect;
import android.graphics.Shader;
import android.graphics.SurfaceTexture;
import android.os.Bundle;
import android.os.Handler;
import android.view.Gravity;
import android.view.PixelCopy;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.TextureView;
import android.view.View;
import android.view.ViewAnimationUtils;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.GridLayout;
import android.widget.LinearLayout;
import android.widget.PopupWindow;
import android.widget.ProgressBar;
import android.widget.TextView;

/** Framework widgets in a window that needs RenderNodes from its first frame. */
public final class WidgetsActivity extends Activity {
    private TextView status;
    private FrameLayout stage;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setBackgroundColor(Color.WHITE);
        status = new TextView(this);
        status.setTextSize(20);
        status.setText("ready");
        page.addView(status);
        page.addView(blurred(), new LinearLayout.LayoutParams(300, 120));
        GridLayout buttons = new GridLayout(this);
        buttons.setColumnCount(3);
        page.addView(buttons);
        stage = new FrameLayout(this);
        page.addView(stage, new LinearLayout.LayoutParams(-1, 600));
        setContentView(page);
        button(buttons, "Reveal", this::reveal);
        button(buttons, "Spinner", () -> show(new ProgressBar(this), "spinner"));
        button(buttons, "Texture", this::texture);
        button(buttons, "Surface", this::surface);
        button(buttons, "Software", this::softwareLayer);
        button(buttons, "Dialog", () -> new AlertDialog.Builder(this)
                .setTitle("Blur dialog").setView(padded()).setPositiveButton("OK", null).show());
        button(buttons, "Popup", this::popup);
        button(buttons, "Copy", this::copy);
        button(buttons, "Clear", () -> {
            stage.removeAllViews();
            status.setText("clear");
        });
    }

    private void button(GridLayout parent, String label, Runnable action) {
        Button button = new Button(this);
        button.setText(label);
        button.setAllCaps(false);
        button.setOnClickListener(v -> action.run());
        parent.addView(button);
    }

    private View blurred() {
        View view = new View(this);
        view.setBackgroundColor(Color.BLUE);
        view.setRenderEffect(RenderEffect.createBlurEffect(20, 20, Shader.TileMode.CLAMP));
        return view;
    }

    private View padded() {
        FrameLayout frame = new FrameLayout(this);
        frame.setPadding(60, 60, 60, 60);
        frame.addView(blurred(), 300, 200);
        return frame;
    }

    private void show(View view, String text) {
        stage.removeAllViews();
        stage.addView(view, new FrameLayout.LayoutParams(400, 400, Gravity.CENTER));
        status.setText(text);
    }

    private void reveal() {
        View box = new View(this);
        box.setBackgroundColor(Color.GREEN);
        show(box, "reveal");
        box.post(() -> {
            Animator animator = ViewAnimationUtils.createCircularReveal(box, 200, 200, 0, 300);
            animator.setDuration(600);
            animator.addListener(new AnimatorListenerAdapter() {
                @Override
                public void onAnimationEnd(Animator animation) {
                    status.setText("reveal ended");
                }
            });
            animator.start();
        });
    }

    private void texture() {
        TextureView view = new TextureView(this);
        view.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture surface, int width, int height) {
                Canvas canvas = view.lockCanvas();
                canvas.drawColor(Color.RED);
                view.unlockCanvasAndPost(canvas);
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture surface, int width, int height) {}

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture surface) {
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture surface) {
                status.setText("texture updated");
            }
        });
        show(view, "texture");
    }

    private void surface() {
        SurfaceView view = new SurfaceView(this);
        view.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override
            public void surfaceCreated(SurfaceHolder holder) {
                Canvas canvas = holder.lockCanvas();
                canvas.drawColor(Color.MAGENTA);
                holder.unlockCanvasAndPost(canvas);
                status.setText("surface drawn");
            }

            @Override
            public void surfaceChanged(SurfaceHolder holder, int format, int width, int height) {}

            @Override
            public void surfaceDestroyed(SurfaceHolder holder) {}
        });
        show(view, "surface");
    }

    private void softwareLayer() {
        View view = new View(this) {
            @Override
            protected void onDraw(Canvas canvas) {
                Paint paint = new Paint();
                paint.setColor(canvas.isHardwareAccelerated() ? Color.RED : Color.CYAN);
                canvas.drawRect(0, 0, getWidth(), getHeight(), paint);
            }
        };
        view.setLayerType(View.LAYER_TYPE_SOFTWARE, null);
        show(view, "software layer");
    }

    private void popup() {
        TextView close = new TextView(this);
        close.setText("Close popup");
        close.setTextSize(24);
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setBackgroundColor(Color.LTGRAY);
        content.addView(padded());
        content.addView(close);
        PopupWindow popup = new PopupWindow(content, 600, 500, true);
        popup.setElevation(24);
        close.setOnClickListener(v -> popup.dismiss());
        popup.showAtLocation(stage, Gravity.CENTER, 0, 0);
    }

    private void copy() {
        Bitmap bitmap = Bitmap.createBitmap(100, 40, Bitmap.Config.ARGB_8888);
        View blur = ((LinearLayout) status.getParent()).getChildAt(1);
        int[] at = new int[2];
        blur.getLocationInWindow(at);
        PixelCopy.request(getWindow(), new Rect(at[0] + 100, at[1] + 40, at[0] + 200, at[1] + 80),
                bitmap, result -> status.setText("copy " + result + " "
                        + Integer.toHexString(bitmap.getPixel(50, 20))), new Handler());
    }
}
