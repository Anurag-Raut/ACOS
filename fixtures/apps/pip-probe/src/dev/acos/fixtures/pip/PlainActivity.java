package dev.acos.fixtures.pip;

import android.app.Activity;
import android.app.PictureInPictureParams;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Negative twin: an activity whose manifest does not set
 * supportsPictureInPicture. The framework refuses PiP entry with
 * IllegalStateException ("Current activity does not support picture-in-picture.").
 */
public class PlainActivity extends Activity {
    private static final String TAG = "AcosPip";
    private TextView state;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.plain);
        state = (TextView) findViewById(R.id.plain_state);
        state.setText("plain supportsPip=false err=none");
        ((Button) findViewById(R.id.plain_enter)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                try {
                    boolean entered = enterPictureInPictureMode(
                            new PictureInPictureParams.Builder().build());
                    state.setText("plain supportsPip=false entered=" + entered);
                    Log.i(TAG, "plainEnter result=" + entered);
                } catch (Throwable t) {
                    String error = t.getClass().getSimpleName();
                    state.setText("plain supportsPip=false err=" + error);
                    Log.i(TAG, "plainEnter error=" + error);
                }
            }
        });
    }
}
