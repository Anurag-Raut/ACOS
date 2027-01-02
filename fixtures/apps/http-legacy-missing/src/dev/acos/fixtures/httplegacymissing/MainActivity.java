package dev.acos.fixtures.httplegacymissing;

import android.app.Activity;
import android.os.Bundle;
import android.util.Log;
import android.widget.TextView;

public class MainActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        String result;
        try {
            Class.forName("org.apache.http.client.methods.HttpGet");
            result = "http=present";
        } catch (Throwable error) {
            result = "http=missing error=" + error.getClass().getName();
        }
        ((TextView) findViewById(R.id.label)).setText(result);
        Log.i("AcosHttpLegacy", result);
    }
}
