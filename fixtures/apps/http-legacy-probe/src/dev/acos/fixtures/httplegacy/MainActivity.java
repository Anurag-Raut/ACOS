package dev.acos.fixtures.httplegacy;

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
            Class<?> httpGet = Class.forName("org.apache.http.client.methods.HttpGet");
            Object request = httpGet.getConstructor(String.class)
                    .newInstance("http://example.com/");
            Object uri = httpGet.getMethod("getURI").invoke(request);
            result = "http=ok class=" + request.getClass().getName() + " uri=" + uri;
        } catch (Throwable error) {
            result = "http=missing error=" + error.getClass().getName();
        }
        try {
            android.content.pm.PackageManager pm = getPackageManager();
            boolean named = false;
            for (String name : pm.getSystemSharedLibraryNames()) {
                if ("org.apache.http.legacy".equals(name)) named = true;
            }
            boolean listed = false;
            for (android.content.pm.SharedLibraryInfo info : pm.getSharedLibraries(0)) {
                if ("org.apache.http.legacy".equals(info.getName())) listed = true;
            }
            result += " pmsNames=" + named + " pmsList=" + listed;
        } catch (Throwable error) {
            result += " pmsError=" + error.getClass().getName();
        }
        ((TextView) findViewById(R.id.label)).setText(result);
        Log.i("AcosHttpLegacy", result);
    }
}
