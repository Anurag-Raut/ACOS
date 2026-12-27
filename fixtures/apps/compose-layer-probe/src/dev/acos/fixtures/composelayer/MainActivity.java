package dev.acos.fixtures.composelayer;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RenderEffect;
import android.graphics.Shader;
import android.os.Bundle;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import androidx.compose.ui.graphics.AndroidCanvas_androidKt;
import androidx.compose.ui.graphics.AndroidGraphicsContext_androidKt;
import androidx.compose.ui.graphics.AndroidImageBitmap_androidKt;
import androidx.compose.ui.graphics.AndroidRenderEffect_androidKt;
import androidx.compose.ui.graphics.GraphicsContext;
import androidx.compose.ui.graphics.ImageBitmap;
import androidx.compose.ui.graphics.drawscope.DrawScope;
import androidx.compose.ui.graphics.layer.GraphicsLayer;
import androidx.compose.ui.unit.DensityKt;
import androidx.compose.ui.unit.LayoutDirection;
import java.lang.reflect.Method;
import kotlin.Unit;
import kotlin.coroutines.Continuation;
import kotlin.coroutines.CoroutineContext;
import kotlin.coroutines.EmptyCoroutineContext;
import kotlin.jvm.functions.Function1;

/** Seven Compose {@code GraphicsLayer}s, one property each, without the Compose compiler. */
public final class MainActivity extends Activity {
    private static final int WIDTH = 260;
    private static final int HEIGHT = 180;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setBackgroundColor(Color.WHITE);
        Layers layers = new Layers(this);
        Button copy = new Button(this);
        copy.setText("To bitmap");
        copy.setAllCaps(false);
        copy.setOnClickListener(v -> copy.setText(layers.toBitmap()));
        page.addView(copy);
        page.addView(layers, new LinearLayout.LayoutParams(-1, -1));
        setContentView(page);
    }

    static final class Layers extends FrameLayout {
        private final GraphicsLayer[] layers = new GraphicsLayer[7];
        private final GraphicsLayer copied;

        Layers(Activity activity) {
            super(activity);
            setWillNotDraw(false);
            GraphicsContext context =
                    AndroidGraphicsContext_androidKt.GraphicsContext((ViewGroup) this);
            for (int i = 0; i < layers.length; i++) {
                layers[i] = context.createGraphicsLayer();
                record(layers[i], "L" + i);
                call(layers[i], "setTopLeft-", pack(120 + (i % 2) * 460, 80 + (i / 2) * 420));
            }
            copied = context.createGraphicsLayer();
            record(copied, "copy");
            layers[1].setTranslationX(60);
            layers[1].setTranslationY(40);
            layers[2].setAlpha(0.5f);
            layers[3].setRotationZ(20);
            layers[4].setScaleX(1.4f);
            layers[4].setScaleY(1.4f);
            layers[5].setRenderEffect(AndroidRenderEffect_androidKt.asComposeRenderEffect(
                    RenderEffect.createBlurEffect(20, 20, Shader.TileMode.DECAL)));
            layers[6].setShadowElevation(40);
        }

        private static void record(GraphicsLayer layer, String text) {
            Function1<DrawScope, Unit> draw = scope -> {
                Canvas canvas = AndroidCanvas_androidKt.getNativeCanvas(
                        scope.getDrawContext().getCanvas());
                Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
                paint.setColor(Color.rgb(30, 90, 200));
                canvas.drawRect(0, 0, WIDTH, HEIGHT, paint);
                paint.setColor(Color.YELLOW);
                paint.setTextSize(60);
                canvas.drawText(text, 60, 110, paint);
                return Unit.INSTANCE;
            };
            call(layer, "record-", DensityKt.Density(2.625f, 1), LayoutDirection.Ltr,
                    pack(WIDTH, HEIGHT), draw);
        }

        /** {@code GraphicsLayer.toImageBitmap()}: its size and three of its pixels. */
        String toBitmap() {
            Object result = copied.toImageBitmap(new Continuation<ImageBitmap>() {
                @Override
                public CoroutineContext getContext() {
                    return EmptyCoroutineContext.INSTANCE;
                }

                @Override
                public void resumeWith(Object value) {}
            });
            if (!(result instanceof ImageBitmap)) {
                return "suspended " + result;
            }
            Bitmap bitmap = AndroidImageBitmap_androidKt.asAndroidBitmap((ImageBitmap) result)
                    .copy(Bitmap.Config.ARGB_8888, false);
            return "bitmap " + bitmap.getWidth() + "x" + bitmap.getHeight() + " "
                    + Integer.toHexString(bitmap.getPixel(5, 5)) + " "
                    + Integer.toHexString(bitmap.getPixel(WIDTH - 5, HEIGHT - 5)) + " "
                    + Integer.toHexString(bitmap.getPixel(70, 90));
        }

        @Override
        protected void onDraw(Canvas canvas) {
            for (GraphicsLayer layer : layers) {
                layer.draw$ui_graphics_release(AndroidCanvas_androidKt.Canvas(canvas), null);
            }
        }

        /** Java cannot name a Kotlin function with an inline class: its name has a hash. */
        private static void call(Object owner, String prefix, Object... arguments) {
            try {
                for (Method method : owner.getClass().getDeclaredMethods()) {
                    if (method.getName().startsWith(prefix)
                            && method.getParameterCount() == arguments.length) {
                        method.setAccessible(true);
                        method.invoke(owner, arguments);
                        return;
                    }
                }
                throw new NoSuchMethodException(prefix);
            } catch (ReflectiveOperationException e) {
                throw new IllegalStateException(e);
            }
        }

        private static long pack(int x, int y) {
            return ((long) x << 32) | y;
        }
    }
}
