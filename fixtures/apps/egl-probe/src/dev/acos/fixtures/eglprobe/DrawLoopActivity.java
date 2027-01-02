package dev.acos.fixtures.eglprobe;

import android.app.Activity;
import android.graphics.Canvas;
import android.opengl.GLES20;
import android.opengl.GLSurfaceView;
import android.os.Bundle;
import android.util.Log;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.widget.LinearLayout;
import java.util.concurrent.CountDownLatch;
import javax.microedition.khronos.egl.EGLConfig;
import javax.microedition.khronos.opengles.GL10;

/** Draws without a frame clock, so only the display can limit the frame rate. */
public final class DrawLoopActivity extends Activity {
    private static final long RUN_NS = 2_000_000_000L;

    private final CountDownLatch canvasDone = new CountDownLatch(1);

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        SurfaceView canvas = new SurfaceView(this);
        canvas.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override
            public void surfaceCreated(SurfaceHolder holder) {
                new Thread(() -> drawCanvas(holder)).start();
            }

            @Override
            public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {}

            @Override
            public void surfaceDestroyed(SurfaceHolder holder) {}
        });
        GLSurfaceView gl = new GLSurfaceView(this);
        gl.setEGLContextClientVersion(2);
        gl.setRenderer(new LoopRenderer());
        root.addView(canvas, new LinearLayout.LayoutParams(400, 400));
        root.addView(gl, new LinearLayout.LayoutParams(400, 400));
        setContentView(root);
    }

    private void drawCanvas(SurfaceHolder holder) {
        int frames = 0;
        long start = System.nanoTime();
        while (System.nanoTime() - start < RUN_NS) {
            Canvas canvas = holder.lockCanvas();
            canvas.drawColor(0xff000000 + frames * 4);
            holder.unlockCanvasAndPost(canvas);
            frames++;
        }
        report("canvas", frames);
        canvasDone.countDown();
    }

    private static void report(String producer, int frames) {
        Log.i(MainActivity.TAG, producer + " fps=" + frames * 1_000_000_000L / RUN_NS);
    }

    private final class LoopRenderer implements GLSurfaceView.Renderer {
        private int frames;
        private long start;

        @Override
        public void onSurfaceCreated(GL10 unused, EGLConfig config) {}

        @Override
        public void onSurfaceChanged(GL10 unused, int width, int height) {}

        @Override
        public void onDrawFrame(GL10 unused) {
            if (canvasDone.getCount() > 0 || frames < 0) {
                return;
            }
            if (frames == 0) {
                start = System.nanoTime();
            }
            GLES20.glClearColor(0f, (frames % 64) / 64f, 0f, 1f);
            GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
            frames++;
            if (System.nanoTime() - start >= RUN_NS) {
                report("gl", frames);
                frames = -1;
            }
        }
    }
}
