package dev.acos.fixtures.procb;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.util.Log;
import android.widget.TextView;

import java.io.BufferedReader;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

/**
 * A second activity of the **second process** that asks for a document.
 *
 * <p>The scripted answer must reach this activity, not the process's first one
 * and not the primary process:
 *
 * <p>The picked document is read through both the stream and the descriptor
 * APIs. It then asks to create two documents (requests 42 and 43) and writes
 * each through {@code openOutputStream}.
 *
 * <pre>
 * ACOSPROBE b pick asked request=41
 * ACOSPROBE b pick result=-1 text=... fd=...
 * ACOSPROBE b save request=42 result=-1 wrote=ok
 * </pre>
 */
public class ProcBPickActivity extends Activity {
    private static final String TAG = "AcosProcB";
    private static final int REQUEST_PICK = 41;
    private static final int REQUEST_CREATE = 42;
    private static final int REQUEST_OVERWRITE = 43;

    private TextView picked;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        picked = new TextView(this);
        picked.setId(R.id.picked);
        picked.setText("waiting");
        setContentView(picked);
        Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        pick.addCategory(Intent.CATEGORY_OPENABLE);
        pick.setType("text/plain");
        startActivityForResult(pick, REQUEST_PICK);
        Log.i(TAG, "ACOSPROBE b pick asked request=" + REQUEST_PICK);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        Uri uri = data == null ? null : data.getData();
        if (requestCode == REQUEST_PICK) {
            String text = "none";
            if (uri != null) {
                try (InputStream in = getContentResolver().openInputStream(uri)) {
                    text = firstLine(in);
                    try (ParcelFileDescriptor fd =
                                    getContentResolver().openFileDescriptor(uri, "r");
                            InputStream raw = new FileInputStream(fd.getFileDescriptor())) {
                        text += " fd=" + firstLine(raw);
                    }
                } catch (Exception e) {
                    text += " error " + e;
                }
            }
            show("ACOSPROBE b pick result=" + resultCode + " text=" + text);
            create(REQUEST_CREATE);
            return;
        }
        String wrote = "none";
        if (uri != null) {
            try (OutputStream out = getContentResolver().openOutputStream(uri)) {
                out.write(("from-the-guest " + requestCode + "\n")
                        .getBytes(StandardCharsets.UTF_8));
                wrote = "ok";
            } catch (Exception e) {
                wrote = "error " + e;
            }
        }
        show("ACOSPROBE b save request=" + requestCode + " result=" + resultCode
                + " wrote=" + wrote);
        if (requestCode == REQUEST_CREATE) {
            create(REQUEST_OVERWRITE);
        }
    }

    private void create(int requestCode) {
        Intent create = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        create.addCategory(Intent.CATEGORY_OPENABLE);
        create.setType("text/plain");
        startActivityForResult(create, requestCode);
    }

    private void show(String line) {
        Log.i(TAG, line);
        picked.setText(line);
    }

    private static String firstLine(InputStream in) throws IOException {
        return new BufferedReader(new InputStreamReader(in)).readLine();
    }
}
