package dev.acos.fixtures.pickerprobe;

import android.app.Activity;
import android.content.ContentResolver;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.UriPermission;
import android.database.Cursor;
import android.net.Uri;
import android.os.Bundle;
import android.provider.DocumentsContract;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;

/**
 * Picker-family fixture: requests Storage Access Framework document open,
 * the Android 13 photo picker action and the directory tree action, recording
 * what the system answers for each. A selected tree runs a create/write/read
 * roundtrip, a persistable grant, an outside-tree denial and a restore check.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosPickerProbe";
    private static final String OPEN_DOCUMENT = "android.intent.action.OPEN_DOCUMENT";
    private static final String PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String OPEN_TREE = "android.intent.action.OPEN_DOCUMENT_TREE";
    private static final String BODY = "hello-tree\n";
    private static final int REQUEST_TREE = 52;

    private TextView status;
    private SharedPreferences prefs;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        prefs = getSharedPreferences("tree", MODE_PRIVATE);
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
        ((Button) findViewById(R.id.btn_restore)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                restoreTree();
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
            startActivityForResult(intent, REQUEST_TREE);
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
        if (requestCode == REQUEST_TREE) {
            if (resultCode == RESULT_OK && data != null && data.getData() != null) {
                runTreeWorkflow(data.getData(), data.getFlags());
            } else {
                Log.i(TAG, "ACOSPROBE tree-canceled code=" + resultCode);
                status.setText("tree-canceled");
            }
        }
    }

    private void runTreeWorkflow(Uri treeUri, int flags) {
        Log.i(TAG, "ACOSPROBE tree-result uri=" + treeUri + " flags=" + flags);
        try {
            ContentResolver resolver = getContentResolver();
            resolver.takePersistableUriPermission(
                    treeUri,
                    Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            Log.i(TAG, "ACOSPROBE tree-persist ok");
            String treeDocId = DocumentsContract.getTreeDocumentId(treeUri);
            Uri parent = DocumentsContract.buildDocumentUriUsingTree(treeUri, treeDocId);
            Uri created = DocumentsContract.createDocument(resolver, parent, "text/plain", "note.txt");
            if (created == null) {
                throw new IllegalStateException("createDocument returned null");
            }
            Log.i(TAG, "ACOSPROBE tree-created uri=" + created);
            try (OutputStream out = resolver.openOutputStream(created, "w")) {
                if (out == null) {
                    throw new IllegalStateException("openOutputStream returned null");
                }
                out.write(BODY.getBytes(StandardCharsets.UTF_8));
            }
            String read = readAll(resolver, created);
            String name = "none";
            String mime = "none";
            String[] projection = {
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME,
                    DocumentsContract.Document.COLUMN_MIME_TYPE,
            };
            try (Cursor cursor = resolver.query(created, projection, null, null, null)) {
                if (cursor != null && cursor.moveToFirst()) {
                    name = cursor.getString(0);
                    mime = cursor.getString(1);
                }
            }
            Log.i(TAG, "ACOSPROBE tree-roundtrip read=" + read.replace("\n", "\\n")
                    + " mime=" + mime + " name=" + name);
            Uri outside = DocumentsContract.buildDocumentUriUsingTree(
                    treeUri, "primary:DCIM/outside.txt");
            try (Cursor cursor = resolver.query(outside, new String[] {
                    DocumentsContract.Document.COLUMN_DISPLAY_NAME}, null, null, null)) {
                Log.i(TAG, "ACOSPROBE tree-outside-denied=none rows=" + (cursor == null ? -1 : cursor.getCount()));
            } catch (Throwable t) {
                Log.i(TAG, "ACOSPROBE tree-outside-denied=" + t.getClass().getName());
            }
            prefs.edit().putString("tree_uri", treeUri.toString())
                    .putString("doc_uri", created.toString()).commit();
            Log.i(TAG, "ACOSPROBE tree-ok");
            status.setText("tree-ok");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE tree-error class=" + t.getClass().getName()
                    + " msg=" + String.valueOf(t.getMessage()).replace("\n", " "));
            status.setText("tree-error=" + t.getClass().getSimpleName());
        }
    }

    private static String readAll(ContentResolver resolver, Uri uri) throws Exception {
        try (InputStream in = resolver.openInputStream(uri)) {
            if (in == null) {
                throw new IllegalStateException("openInputStream returned null");
            }
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            byte[] buffer = new byte[256];
            int n;
            while ((n = in.read(buffer)) > 0) {
                bytes.write(buffer, 0, n);
            }
            return new String(bytes.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    private void restoreTree() {
        String treeText = prefs.getString("tree_uri", null);
        String docText = prefs.getString("doc_uri", null);
        if (treeText == null || docText == null) {
            Log.i(TAG, "ACOSPROBE restore-error no-saved-uri");
            status.setText("restore-error");
            return;
        }
        try {
            ContentResolver resolver = getContentResolver();
            Uri treeUri = Uri.parse(treeText);
            boolean persisted = false;
            boolean rw = false;
            for (UriPermission permission : resolver.getPersistedUriPermissions()) {
                if (permission.getUri().equals(treeUri)) {
                    persisted = true;
                    rw = permission.isReadPermission() && permission.isWritePermission();
                }
            }
            String read = readAll(resolver, Uri.parse(docText));
            Log.i(TAG, "ACOSPROBE restore persisted=" + persisted + " rw=" + rw
                    + " read=" + read.replace("\n", "\\n"));
            status.setText("restore-ok");
        } catch (Throwable t) {
            Log.i(TAG, "ACOSPROBE restore-error class=" + t.getClass().getName());
            status.setText("restore-error=" + t.getClass().getSimpleName());
        }
    }
}
