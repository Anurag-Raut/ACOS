package dev.acos.fixtures.rendernode;

import android.app.Activity;
import android.content.Context;
import android.graphics.BlendMode;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.ColorMatrix;
import android.graphics.ColorMatrixColorFilter;
import android.graphics.Paint;
import android.graphics.RecordingCanvas;
import android.graphics.RenderEffect;
import android.graphics.RenderNode;
import android.graphics.Shader.TileMode;
import android.os.Bundle;
import android.view.View;

/** Blurred RenderNodes with each edge mode, alone and as a part of other effects. */
public final class EdgesActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        View edges = new Edges(this);
        edges.setContentDescription("edges");
        setContentView(edges);
    }

    static final class Edges extends View {
        private static final int SIZE = 220;
        private static final int STEP = 340;
        private final RenderNode[] tiles = new RenderNode[9];

        Edges(Context context) {
            super(context);
            ColorMatrix gray = new ColorMatrix();
            gray.setSaturation(0);
            RenderEffect clamp = blur(TileMode.CLAMP);
            RenderEffect[] effects = {
                clamp,
                blur(TileMode.REPEAT),
                blur(TileMode.MIRROR),
                RenderEffect.createColorFilterEffect(new ColorMatrixColorFilter(gray), clamp),
                RenderEffect.createChainEffect(RenderEffect.createOffsetEffect(40, 20), clamp),
                clamp,
                RenderEffect.createBlendModeEffect(clamp,
                        RenderEffect.createOffsetEffect(60, 60), BlendMode.SRC_OVER),
                RenderEffect.createBlurEffect(90, 5, TileMode.CLAMP),
                blur(TileMode.DECAL),
            };
            for (int i = 0; i < tiles.length; i++) {
                tiles[i] = new RenderNode("edge " + i);
                tiles[i].setPosition(0, 0, SIZE, SIZE);
                tiles[i].setClipToBounds(i != 5 && i != 8);
                tiles[i].setRenderEffect(effects[i]);
                RecordingCanvas canvas = tiles[i].beginRecording();
                Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
                canvas.drawColor(Color.rgb(40, 120, 220));
                paint.setColor(Color.YELLOW);
                canvas.drawRect(0, 0, SIZE, 40, paint);
                paint.setColor(Color.RED);
                canvas.drawCircle(SIZE, SIZE * .6f, 80, paint);
                tiles[i].endRecording();
            }
        }

        private static RenderEffect blur(TileMode edge) {
            return RenderEffect.createBlurEffect(30, 30, edge);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            canvas.drawColor(Color.WHITE);
            for (int i = 0; i < tiles.length; i++) {
                canvas.save();
                canvas.translate(80 + (i % 3) * STEP, 300 + (i / 3) * STEP);
                canvas.drawRenderNode(tiles[i]);
                canvas.restore();
            }
        }
    }
}
