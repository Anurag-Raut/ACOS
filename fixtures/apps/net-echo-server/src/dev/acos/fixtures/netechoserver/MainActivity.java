package dev.acos.fixtures.netechoserver;

import android.app.Activity;
import android.os.Bundle;
import android.widget.TextView;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintWriter;
import java.net.InetAddress;
import java.net.ServerSocket;
import java.net.Socket;

/**
 * Loopback echo server for `adb forward tcp:N tcp:M` proofs: listens on
 * 127.0.0.1:19090 and echoes each line as "echo:<line>".
 */
public class MainActivity extends Activity {
    public static final int PORT = 19090;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        TextView status = new TextView(this);
        status.setId(R.id.status);
        status.setText("starting");
        setContentView(status);
        new Thread(() -> {
            try (ServerSocket server =
                    new ServerSocket(PORT, 4, InetAddress.getByName("127.0.0.1"))) {
                runOnUiThread(() -> status.setText("listening"));
                while (true) {
                    try (Socket socket = server.accept()) {
                        BufferedReader in = new BufferedReader(
                                new InputStreamReader(socket.getInputStream()));
                        PrintWriter out = new PrintWriter(socket.getOutputStream(), true);
                        String line;
                        while ((line = in.readLine()) != null) {
                            out.println("echo:" + line);
                        }
                    } catch (Throwable ignored) {
                    }
                }
            } catch (Throwable t) {
                runOnUiThread(() -> status.setText(
                        "error:" + t.getClass().getSimpleName() + "|" + t.getMessage()));
            }
        }).start();
    }
}
