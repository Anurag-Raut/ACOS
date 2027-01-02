package dev.acos.fixtures.applanguage;

import android.app.Activity;
import android.app.LocaleManager;
import android.content.res.Configuration;
import android.os.Bundle;
import android.os.LocaleList;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class ConfigActivity extends Activity {
    private static final String TAG = "AcosAppLanguageCfg";

    private TextView sStatus;
    private TextView sNewConfig;

    private String describe(String name, Configuration cfg) {
        String dir = cfg.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr";
        return name + "=loc:" + cfg.getLocales().toLanguageTags() + ",dir:" + dir;
    }

    private void update(Configuration reported) {
        Configuration res = getResources().getConfiguration();
        if (sStatus != null) {
            sStatus.setText(describe("res", res));
        }
        if (sNewConfig != null) {
            sNewConfig.setText(reported == null ? "new=none" : describe("new", reported));
        }
        Log.i(TAG, (sStatus == null ? "" : sStatus.getText())
                + ";" + (sNewConfig == null ? "" : sNewConfig.getText()));
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.config);
        sStatus = (TextView) findViewById(R.id.status);
        sNewConfig = (TextView) findViewById(R.id.newcfg);
        ((Button) findViewById(R.id.btn_fr_ar)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                LocaleManager lm = getSystemService(LocaleManager.class);
                Log.i(TAG, "tap=fr,ar");
                lm.setApplicationLocales(LocaleList.forLanguageTags("fr,ar"));
            }
        });
        update(getResources().getConfiguration());
        Log.i(TAG, "onCreate");
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        ((TextView) findViewById(R.id.message)).setText(getString(R.string.greeting));
        update(newConfig);
        Log.i(TAG, "onConfigurationChanged");
    }
}
