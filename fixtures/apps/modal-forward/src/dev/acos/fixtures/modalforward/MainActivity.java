package dev.acos.fixtures.modalforward;

import android.app.Activity;
import android.app.AlertDialog;
import android.os.Bundle;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

public class MainActivity extends Activity {
    private TextView status;
    private ForwardingGroup forwarding;
    private AlertDialog dialog;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        FrameLayout root = (FrameLayout) findViewById(R.id.root);
        forwarding = new ForwardingGroup(this);
        root.addView(forwarding, new FrameLayout.LayoutParams(1, 1));
        LinearLayout content = (LinearLayout) findViewById(R.id.content);
        WrapperGroup wrapper = new WrapperGroup(this);
        TextView wrapped = new TextView(this);
        wrapped.setText("Wrapped label");
        wrapper.addInner(wrapped);
        content.addView(wrapper, new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT));
        ((Button) findViewById(R.id.show)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                showModal();
            }
        });
    }

    private void showModal() {
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        TextView body = new TextView(this);
        body.setText("Modal body");
        Button close = new Button(this);
        close.setText("Close");
        close.setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                status.setText("Closed");
                if (dialog != null) {
                    dialog.dismiss();
                }
            }
        });
        content.addView(body);
        content.addView(close);
        dialog = new AlertDialog.Builder(this).setView(content).create();
        dialog.show();
        forwarding.setTarget(content);
    }

    @Override
    protected void onDestroy() {
        if (dialog != null) {
            dialog.dismiss();
            dialog = null;
        }
        forwarding.setTarget((ViewGroup) null);
        super.onDestroy();
    }
}
