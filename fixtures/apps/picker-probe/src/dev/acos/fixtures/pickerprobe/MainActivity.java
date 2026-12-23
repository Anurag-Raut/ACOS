package dev.acos.fixtures.pickerprobe;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Picker-family fixture: requests Storage Access Framework document open,
 * the Android 13 photo picker action and the directory tree action, recording
 * what the system answers for each.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosPickerProbe";
    private static final String OPEN_DOCUMENT = "android.intent.action.OPEN_DOCUMENT";
    private static final String PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String OPEN_TREE = "android.intent.action.OPEN_DOCUMENT_TREE";

    private TextView status;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        ((Button) findViewById(R.id.btn_open_document)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                openDocument();
            }
        });
        ((Button) findViewById(R.id.btn_pick_images)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                pickImages();
            }
        });
        ((Button) findViewById(R.id.btn_tree)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                openTree();
            }
        });
    }

    private void openDocument() {
        Intent intent = new Intent(OPEN_DOCUMENT);
        intent.setType("image/*");
        try {
            startActivityForResult(intent, 50);
            Log.i(TAG, "ACOSPROBE pick-request action=" + OPEN_DOCUMENT
                    + " type=image/* request=50");
            status.setText("open-request recorded");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE open-refused class=" + t.getClass().getName());
            status.setText("open-refused=" + t.getClass().getSimpleName());
        }
    }

    private void pickImages() {
        Intent intent = new Intent(PICK_IMAGES);
        intent.setType("image/*");
        try {
            startActivityForResult(intent, 51);
            Log.i(TAG, "ACOSPROBE pick-request action=" + PICK_IMAGES
                    + " type=image/* request=51");
            status.setText("pick-request recorded");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE pick-refused class=" + t.getClass().getName());
            status.setText("pick-refused=" + t.getClass().getSimpleName());
        }
    }

    private void openTree() {
        Intent intent = new Intent(OPEN_TREE);
        try {
            startActivityForResult(intent, 52);
            Log.i(TAG, "ACOSPROBE tree-started");
            status.setText("tree-started");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE tree-refused class=" + t.getClass().getName());
            status.setText("tree-refused=" + t.getClass().getSimpleName());
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Log.i(TAG, "ACOSPROBE result request=" + requestCode + " code=" + resultCode);
        status.setText("result request=" + requestCode + " code=" + resultCode);
    }
}
