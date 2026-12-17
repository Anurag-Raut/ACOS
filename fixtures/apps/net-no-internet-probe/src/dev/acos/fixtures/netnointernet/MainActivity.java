package dev.acos.fixtures.netnointernet;

import android.app.Activity;
import android.os.Bundle;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;

public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        TextView status = new TextView(this);
        status.setId(R.id.status);
        status.setText("pending");
        root.addView(status, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        TextView result = new TextView(this);
        result.setId(R.id.result);
        result.setText("pending");
        root.addView(result, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);
        new Thread(() -> {
            String text;
            try {
                try (ServerSocket server = new ServerSocket(0, 1, InetAddress.getByName("127.0.0.1"))) {
                    try (Socket c = new Socket(InetAddress.getByName("127.0.0.1"), server.getLocalPort())) {
                        text = "connected";
                    }
                }
            } catch (Throwable t) {
                text = t.getClass().getName() + "|" + t.getMessage();
            }
            final String r = "result=" + text;
            runOnUiThread(() -> {
                result.setText(r);
                status.setText("done");
            });
        }).start();
    }
}
