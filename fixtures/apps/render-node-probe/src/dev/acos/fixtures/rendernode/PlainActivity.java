package dev.acos.fixtures.rendernode;

import android.app.Activity;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.RenderNode;
import android.os.Bundle;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ListView;
import android.widget.ArrayAdapter;

/** A window that never needs a RenderNode, and an app canvas that cannot draw one. */
public final class PlainActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        page.setBackgroundColor(Color.WHITE);
        Button own = new Button(this);
        own.setText("Own canvas");
        own.setAllCaps(false);
        own.setElevation(12);
        own.setOnClickListener(v -> {
            RenderNode node = new RenderNode("own");
            node.setPosition(0, 0, 10, 10);
            node.beginRecording().drawColor(Color.RED);
            node.endRecording();
            Canvas canvas = new Canvas(Bitmap.createBitmap(10, 10, Bitmap.Config.ARGB_8888));
            try {
                canvas.drawRenderNode(node);
                own.setText("Drawn");
            } catch (IllegalArgumentException e) {
                own.setText(e.getMessage() + ", window " + v.isHardwareAccelerated());
            }
        });
        page.addView(own);
        String[] rows = new String[60];
        for (int i = 0; i < rows.length; i++) {
            rows[i] = "Row " + i;
        }
        ListView list = new ListView(this);
        list.setAdapter(new ArrayAdapter<>(this, android.R.layout.simple_list_item_1, rows));
        page.addView(list, new LinearLayout.LayoutParams(-1, -1));
        setContentView(page);
    }
}
