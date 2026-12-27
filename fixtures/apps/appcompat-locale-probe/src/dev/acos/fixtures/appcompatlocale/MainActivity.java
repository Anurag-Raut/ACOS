package dev.acos.fixtures.appcompatlocale;

import android.app.LocaleManager;
import android.content.res.Configuration;
import android.os.Bundle;
import android.os.LocaleList;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import androidx.appcompat.app.AppCompatActivity;
import androidx.appcompat.app.AppCompatDelegate;
import androidx.core.os.LocaleListCompat;

/**
 * AppCompat 1.7.0 locale fixture: changes its own language through
 * AppCompatDelegate.setApplicationLocales (the platform LocaleManager on
 * API 33+), shows the resolved text and layout direction, and returns both the
 * AppCompat and platform application locale lists.
 */
public class MainActivity extends AppCompatActivity {
    private static final String TAG = "AcosAppCompatLocale";

    private TextView sMessage;
    private TextView sStatus;

    private static String state(AppCompatActivity activity) {
        Configuration cfg = activity.getResources().getConfiguration();
        String dir = cfg.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr";
        String appCompat = "err";
        String platform = "err";
        try {
            appCompat = AppCompatDelegate.getApplicationLocales().toLanguageTags();
        } catch (Throwable t) {
            appCompat = "err:" + t;
        }
        try {
            LocaleManager lm = activity.getSystemService(LocaleManager.class);
            platform = lm == null ? "null" : lm.getApplicationLocales().toLanguageTags();
        } catch (Throwable t) {
            platform = "err:" + t;
        }
        return "appc=" + appCompat
                + " plat=" + platform
                + " loc=" + cfg.getLocales().toLanguageTags()
                + " res=" + activity.getString(R.string.greeting)
                + " dir=" + dir;
    }

    private void update() {
        if (sMessage != null) {
            sMessage.setText(getString(R.string.greeting));
        }
        if (sStatus != null) {
            String line = state(this);
            sStatus.setText(line);
            Log.i(TAG, "state " + line);
        }
    }

    private void setLocales(String tags, String label) {
        Log.i(TAG, "tap=" + label);
        try {
            AppCompatDelegate.setApplicationLocales(
                    LocaleListCompat.forLanguageTags(tags));
        } catch (Throwable t) {
            Log.i(TAG, "set failed " + t);
            if (sStatus != null) {
                sStatus.setText("error=" + t);
            }
        }
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        sMessage = (TextView) findViewById(R.id.message);
        sStatus = (TextView) findViewById(R.id.status);
        ((Button) findViewById(R.id.btn_cy_ar)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales("cy,ar", "cy,ar");
            }
        });
        ((Button) findViewById(R.id.btn_cy_de)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales("cy,de", "cy,de");
            }
        });
        ((Button) findViewById(R.id.btn_de)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales("de", "de");
            }
        });
        ((Button) findViewById(R.id.btn_system)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales("", "system");
            }
        });
        update();
        Log.i(TAG, "onCreate");
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        update();
        Log.i(TAG, "onConfigurationChanged");
    }
}
