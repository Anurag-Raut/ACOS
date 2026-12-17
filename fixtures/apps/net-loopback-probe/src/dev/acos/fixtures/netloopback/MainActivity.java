package dev.acos.fixtures.netloopback;

import android.app.Activity;
import android.os.Bundle;
import android.view.ViewGroup;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.io.PrintWriter;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;

public class MainActivity extends Activity {
    private TextView status;
    private TextView echo;
    private TextView ipv6;
    private TextView localhost;
    private TextView localip;
    private TextView external;
    private TextView dns;

    private TextView line(LinearLayout root, int id, String text) {
        TextView v = new TextView(this);
        v.setId(id);
        v.setText(text);
        root.addView(v, new LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        return v;
    }

    private String echoOn(InetAddress addr) throws Exception {
        try (ServerSocket server = new ServerSocket(0, 1, addr)) {
            final int port = server.getLocalPort();
            Thread t = new Thread(() -> {
                try (Socket s = server.accept()) {
                    new BufferedReader(new InputStreamReader(s.getInputStream())).readLine();
                    PrintWriter w = new PrintWriter(s.getOutputStream(), true);
                    w.println("pong");
                } catch (Throwable ignored) {
                }
            });
            t.start();
            try (Socket c = new Socket(addr, port)) {
                c.setSoTimeout(5000);
                new PrintWriter(c.getOutputStream(), true).println("ping");
                String line = new BufferedReader(new InputStreamReader(c.getInputStream())).readLine();
                t.join(2000);
                return line == null ? "empty" : line;
            }
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = line(root, R.id.status, "pending");
        echo = line(root, R.id.echo, "pending");
        ipv6 = line(root, R.id.ipv6, "pending");
        localhost = line(root, R.id.localhost, "pending");
        localip = line(root, R.id.localip, "pending");
        external = line(root, R.id.external, "pending");
        dns = line(root, R.id.dns, "pending");
        setContentView(root);
        new Thread(() -> {
            String echoText;
            String ipv6Text;
            String localhostText;
            String localipText;
            String externalText;
            String dnsText;
            try {
                echoText = echoOn(InetAddress.getByName("127.0.0.1"));
            } catch (Throwable t) {
                echoText = "error:" + t.getClass().getName() + "|" + t.getMessage();
            }
            try {
                ipv6Text = echoOn(InetAddress.getByName("::1"));
            } catch (Throwable t) {
                ipv6Text = "error:" + t.getClass().getName() + "|" + t.getMessage();
            }
            try {
                localhostText = InetAddress.getByName("localhost").getHostAddress();
            } catch (Throwable t) {
                localhostText = "error:" + t.getClass().getName() + "|" + t.getMessage();
            }
            try {
                localipText = InetAddress.getLocalHost().getHostAddress();
            } catch (Throwable t) {
                localipText = "error:" + t.getClass().getName() + "|" + t.getMessage();
            }
            try {
                Socket s = new Socket();
                s.connect(new InetSocketAddress("192.0.2.1", 80), 3000);
                s.close();
                externalText = "connected";
            } catch (Throwable t) {
                externalText = t.getClass().getName() + "|" + t.getMessage();
            }
            try {
                InetAddress.getByName("example.com");
                dnsText = "resolved";
            } catch (Throwable t) {
                dnsText = t.getClass().getName() + "|" + t.getMessage();
            }
            final String e = echoText;
            final String i6 = ipv6Text;
            final String lh = localhostText;
            final String li = localipText;
            final String ex = externalText;
            final String dn = dnsText;
            runOnUiThread(() -> {
                echo.setText(e);
                ipv6.setText(i6);
                localhost.setText(lh);
                localip.setText(li);
                external.setText(ex);
                dns.setText(dn);
                status.setText("done");
            });
        }).start();
    }
}
