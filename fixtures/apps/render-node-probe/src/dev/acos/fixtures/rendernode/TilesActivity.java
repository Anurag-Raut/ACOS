package dev.acos.fixtures.rendernode;

import android.app.Activity;
import android.content.Context;
import android.graphics.BlendMode;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorMatrix;
import android.graphics.ColorMatrixColorFilter;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.RecordingCanvas;
import android.graphics.Rect;
import android.graphics.RenderEffect;
import android.graphics.RenderNode;
import android.graphics.Shader;
import android.os.Bundle;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;

/** Twelve RenderNodes, one property each, drawn on the canvas of the window. */
public final class TilesActivity extends Activity {
    private static final int SIZE = 300;
    private static final int STEP = 345;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setBackgroundColor(Color.WHITE);
        Tiles tiles = new Tiles(this);
        Button change = new Button(this);
        change.setText("Change");
        change.setAllCaps(false);
        change.setOnClickListener(v -> change.setText("Changed " + tiles.changeNested()));
        page.addView(change);
        page.addView(tiles, new LinearLayout.LayoutParams(-1, -1));
        setContentView(page);
    }

    static final class Tiles extends View {
        private final RenderNode[] tiles = new RenderNode[12];
        private final RenderNode nested = new RenderNode("nested");
        private int changes;

        Tiles(Context context) {
            super(context);
            nested.setPosition(60, 60, 240, 240);
            record(nested, Color.MAGENTA);
            for (int i = 0; i < tiles.length; i++) {
                tiles[i] = new RenderNode("tile " + i);
                tiles[i].setPosition(0, 0, SIZE, SIZE);
                record(tiles[i], i == 4 ? Color.WHITE : Color.rgb(40, 120, 220));
            }
            tiles[1].setAlpha(0.5f);
            tiles[2].setRotationZ(20);
            tiles[2].setScaleX(0.7f);
            tiles[2].setScaleY(0.7f);
            tiles[3].setOutline(roundRect(0, 80));
            tiles[3].setClipToOutline(true);
            tiles[4].setOutline(roundRect(10, 0));
            tiles[4].setElevation(40);
            tiles[5].setRenderEffect(RenderEffect.createBlurEffect(18, 18, Shader.TileMode.DECAL));
            Paint multiply = new Paint();
            multiply.setBlendMode(BlendMode.MULTIPLY);
            tiles[6].setUseCompositingLayer(true, multiply);
            RecordingCanvas canvas = tiles[7].beginRecording();
            canvas.drawColor(Color.YELLOW);
            canvas.rotate(10, 150, 150);
            canvas.drawRenderNode(nested);
            tiles[7].endRecording();
            ColorMatrix gray = new ColorMatrix();
            gray.setSaturation(0);
            Paint grayPaint = new Paint();
            grayPaint.setColorFilter(new ColorMatrixColorFilter(gray));
            tiles[8].setUseCompositingLayer(true, grayPaint);
            tiles[9].setRotationY(40);
            tiles[9].setCameraDistance(2000);
            tiles[10].setClipRect(new Rect(40, 40, 200, 260));
            tiles[11].setAlpha(0.5f);
            tiles[11].setHasOverlappingRendering(false);
        }

        /** Change only the nested node: the tile around it is not recorded again. */
        int changeNested() {
            changes++;
            nested.setTranslationX(30 * changes);
            record(nested, changes % 2 == 1 ? Color.GREEN : Color.MAGENTA);
            invalidate();
            return changes;
        }

        private static Outline roundRect(int inset, int radius) {
            Outline outline = new Outline();
            outline.setRoundRect(inset, inset, SIZE - inset, SIZE - inset, radius);
            outline.setAlpha(1);
            return outline;
        }

        private static void record(RenderNode node, int color) {
            RecordingCanvas canvas = node.beginRecording();
            Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
            paint.setColor(color);
            canvas.drawRect(10, 10, node.getWidth() - 10, node.getHeight() - 10, paint);
            paint.setColor(Color.RED);
            canvas.drawCircle(node.getWidth() * .6f, node.getHeight() * .6f,
                    node.getWidth() * .3f, paint);
            node.endRecording();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            Paint stripe = new Paint();
            stripe.setColor(Color.rgb(200, 240, 200));
            for (int y = 0; y < getHeight(); y += 60) {
                canvas.drawRect(0, y, getWidth(), y + 30, stripe);
            }
            canvas.enableZ();
            for (int i = 0; i < tiles.length; i++) {
                canvas.save();
                canvas.translate(20 + (i % 3) * STEP, 40 + (i / 3) * STEP);
                canvas.drawRenderNode(tiles[i]);
                canvas.restore();
            }
            canvas.disableZ();
        }
    }
}
