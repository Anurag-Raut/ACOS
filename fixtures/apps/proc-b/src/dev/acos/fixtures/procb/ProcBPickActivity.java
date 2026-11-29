package dev.acos.fixtures.procb;

import android.app.Activity;
import android.app.Fragment;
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
 * each through {@code openOutputStream}. Last, a platform {@link Fragment} of
 * this activity asks for a document (request 44) and must get the answer
 * itself.
 *
 * <pre>
 * ACOSPROBE b pick asked request=41
 * ACOSPROBE b pick result=-1 text=... fd=...
 * ACOSPROBE b save request=42 result=-1 wrote=ok
 * ACOSPROBE b fragment request=44 result=-1 text=...
 * </pre>
 */
public class ProcBPickActivity extends Activity {
    private static final String TAG = "AcosProcB";
    private static final int REQUEST_PICK = 41;
    private static final int REQUEST_CREATE = 42;
    private static final int REQUEST_OVERWRITE = 43;
    private static final int REQUEST_FRAGMENT = 44;

    private TextView picked;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        picked = new TextView(this);
        picked.setId(R.id.picked);
        picked.setText("waiting");
        setContentView(picked);
        getFragmentManager().beginTransaction().add(new PickFragment(), "pick").commit();
        startActivityForResult(openText(), REQUEST_PICK);
        Log.i(TAG, "ACOSPROBE b pick asked request=" + REQUEST_PICK);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQUEST_FRAGMENT) {
            show("ACOSPROBE b activity got the fragment result");
            return;
        }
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
        } else {
            getFragmentManager().findFragmentByTag("pick")
                    .startActivityForResult(openText(), REQUEST_FRAGMENT);
        }
    }

    /** A headless platform fragment awaiting its own picker result. */
    public static class PickFragment extends Fragment {
        @Override
        public void onActivityResult(int requestCode, int resultCode, Intent data) {
            String text = "none";
            if (data != null && data.getData() != null) {
                try (InputStream in =
                        getActivity().getContentResolver().openInputStream(data.getData())) {
                    text = firstLine(in);
                } catch (Exception e) {
                    text = "error " + e;
                }
            }
            ((ProcBPickActivity) getActivity()).show("ACOSPROBE b fragment request="
                    + requestCode + " result=" + resultCode + " text=" + text);
        }
    }

    private static Intent openText() {
        Intent pick = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        pick.addCategory(Intent.CATEGORY_OPENABLE);
        pick.setType("text/plain");
        return pick;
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
