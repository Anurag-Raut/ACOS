package dev.acos.fixtures.rendernode;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.widget.Button;
import android.widget.LinearLayout;

/** One button for each page. This window needs no RenderNode. */
public final class MenuActivity extends Activity {
    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        LinearLayout page = new LinearLayout(this);
        page.setOrientation(LinearLayout.VERTICAL);
        page.setFitsSystemWindows(true);
        add(page, "Tiles", TilesActivity.class);
        add(page, "Edges", EdgesActivity.class);
        add(page, "Widgets", WidgetsActivity.class);
        add(page, "Plain", PlainActivity.class);
        add(page, "Windows", WindowsActivity.class);
        setContentView(page);
    }

    private void add(LinearLayout page, String label, Class<? extends Activity> target) {
        Button button = new Button(this);
        button.setText(label);
        button.setAllCaps(false);
        button.setOnClickListener(v -> startActivity(new Intent(this, target)));
        page.addView(button);
    }
}
