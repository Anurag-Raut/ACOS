package dev.acos.fixtures.testlab;

import android.app.Activity;
import android.os.Bundle;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.TextView;

/** One text field, one button, and a button below the visible screen. */
public final class MainActivity extends Activity {
    private static final int ROWS = 60;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(R.layout.main);
        EditText name = findViewById(R.id.name);
        TextView result = findViewById(R.id.result);
        LinearLayout rows = findViewById(R.id.rows);
        for (int i = 0; i < ROWS; i++) {
            TextView row = new TextView(this);
            row.setText("Row " + i);
            row.setTextSize(20);
            rows.addView(row, i);
        }
        findViewById(R.id.greet).setOnClickListener(
                view -> result.setText(Greeter.greet(name.getText().toString())));
        findViewById(R.id.finish).setOnClickListener(view -> result.setText("Finished"));
    }
}
