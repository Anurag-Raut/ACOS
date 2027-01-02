package dev.acos.fixtures.applanguage;

import android.app.Activity;
import android.app.LocaleConfig;
import android.app.LocaleManager;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.res.Configuration;
import android.os.Bundle;
import android.os.LocaleList;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

/**
 * Platform LocaleManager fixture: changes its own app locale through
 * setApplicationLocales, shows the resolved text and layout direction, returns
 * application, system and override LocaleConfig state, and records locale
 * broadcasts. An explicit ACTION_NEGATIVE launch runs the cross-package
 * permission and unknown-package probe instead.
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosAppLanguage";
    private static final String NEG_TAG = "AcosAppLanguageNeg";
    private static final String NEG_ACTION =
            "dev.acos.fixtures.applanguage.ACTION_NEGATIVE";
    private static int sBroadcasts = 0;
    private static String sLastBroadcast = "none";
    private static String sOverride = "?";
    private static boolean sReceiverRegistered = false;

    private static TextView sStatus;
    private static TextView sMessage;
    private static Context sApp;

    private final BroadcastReceiver localeReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            sBroadcasts++;
            String pkg = intent.getStringExtra(Intent.EXTRA_PACKAGE_NAME);
            String tags = "absent";
            try {
                LocaleList list = intent.getParcelableExtra(Intent.EXTRA_LOCALE_LIST);
                tags = list == null ? "null" : list.toLanguageTags();
            } catch (Throwable t) {
                tags = "err";
            }
            sLastBroadcast = intent.getAction() + "|" + pkg + "|" + tags;
            Log.i(TAG, "broadcast action=" + intent.getAction() + " pkg=" + pkg + " locales=" + tags);
            if (sApp != null) {
                if (sMessage != null) {
                    sMessage.setText(sApp.getString(R.string.greeting));
                }
                if (sStatus != null) {
                    sStatus.setText(state(sApp));
                }
            }
        }
    };

    private static String state(Context context) {
        Configuration cfg = context.getResources().getConfiguration();
        String cfgTags = cfg.getLocales().toLanguageTags();
        String res = context.getString(R.string.greeting);
        String dir = cfg.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? "rtl" : "ltr";
        String appTags = "null";
        String sysTags = "null";
        try {
            LocaleManager lm = context.getSystemService(LocaleManager.class);
            if (lm != null) {
                appTags = lm.getApplicationLocales().toLanguageTags();
                sysTags = lm.getSystemLocales().toLanguageTags();
            }
        } catch (Throwable t) {
            appTags = "err:" + t;
            sysTags = "err:" + t;
        }
        return "loc=" + cfgTags
                + " res=" + res
                + " dir=" + dir
                + " app=" + appTags
                + " sys=" + sysTags
                + " override=" + sOverride
                + " bc=" + sBroadcasts
                + " last=" + sLastBroadcast;
    }

    private void update() {
        if (sMessage != null) {
            sMessage.setText(getString(R.string.greeting));
        }
        if (sStatus != null) {
            sStatus.setText(state(this));
            Log.i(TAG, "state " + state(this));
        }
    }

    private void setLocales(LocaleManager lm, LocaleList locales, String label) {
        Log.i(TAG, "tap=" + label);
        try {
            lm.setApplicationLocales(locales);
        } catch (Throwable t) {
            Log.i(TAG, "set failed " + t);
            if (sStatus != null) {
                sStatus.setText("error=" + t);
            }
        }
    }

    private void setupOverride(LocaleManager lm) {
        try {
            lm.setOverrideLocaleConfig(
                    new LocaleConfig(LocaleList.forLanguageTags("en,de,ar")));
            LocaleConfig got = lm.getOverrideLocaleConfig();
            if (got == null) {
                sOverride = "null";
            } else {
                sOverride = got.getStatus() + ":"
                        + got.getSupportedLocales().toLanguageTags();
            }
        } catch (Throwable t) {
            sOverride = "err:" + t;
        }
    }

    private static Throwable unwrap(Throwable t) {
        while (t instanceof InvocationTargetException && t.getCause() != null) {
            t = t.getCause();
        }
        return t;
    }

    private String negativeProbe() {
        LocaleManager lm = getSystemService(LocaleManager.class);
        String setResult;
        try {
            Method m = LocaleManager.class.getDeclaredMethod(
                    "setApplicationLocales", String.class, LocaleList.class);
            m.setAccessible(true);
            m.invoke(lm, "dev.acos.fixtures.counter", LocaleList.forLanguageTags("de"));
            setResult = "allowed";
        } catch (Throwable t) {
            Throwable cause = unwrap(t);
            setResult = cause instanceof SecurityException
                    ? "denied " + cause.getMessage()
                    : "error " + cause;
        }
        String getResult;
        try {
            lm.getApplicationLocales("dev.acos.fixtures.counter");
            getResult = "allowed";
        } catch (Throwable t) {
            getResult = t instanceof SecurityException
                    ? "denied " + t.getMessage()
                    : "error " + t;
        }
        String unknownResult;
        try {
            lm.getApplicationLocales("dev.acos.missing");
            unknownResult = "allowed";
        } catch (Throwable t) {
            unknownResult = t instanceof IllegalArgumentException
                    ? "error " + t.getMessage()
                    : "other " + t;
        }
        return "set=" + setResult + ";get=" + getResult + ";unknown=" + unknownResult;
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent launchIntent = getIntent();
        if (launchIntent != null && NEG_ACTION.equals(launchIntent.getAction())) {
            setContentView(R.layout.negative);
            String line = negativeProbe();
            ((TextView) findViewById(R.id.neg_status)).setText(line);
            Log.i(NEG_TAG, line);
            return;
        }
        setContentView(R.layout.main);
        sApp = getApplicationContext();
        sMessage = (TextView) findViewById(R.id.message);
        sStatus = (TextView) findViewById(R.id.status);
        if (!sReceiverRegistered) {
            IntentFilter filter = new IntentFilter();
            filter.addAction(Intent.ACTION_LOCALE_CHANGED);
            filter.addAction(Intent.ACTION_APPLICATION_LOCALE_CHANGED);
            sApp.registerReceiver(localeReceiver, filter, Context.RECEIVER_EXPORTED);
            sReceiverRegistered = true;
        }
        final LocaleManager lm = getSystemService(LocaleManager.class);
        setupOverride(lm);
        ((Button) findViewById(R.id.btn_de)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.forLanguageTags("de"), "de");
            }
        });
        ((Button) findViewById(R.id.btn_ar)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.forLanguageTags("ar"), "ar");
            }
        });
        ((Button) findViewById(R.id.btn_system)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.getEmptyLocaleList(), "system");
            }
        });
        ((Button) findViewById(R.id.btn_fr_ar)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.forLanguageTags("fr,ar"), "fr,ar");
            }
        });
        ((Button) findViewById(R.id.btn_fr_de)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.forLanguageTags("fr,de"), "fr,de");
            }
        });
        ((Button) findViewById(R.id.btn_ar_de)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                setLocales(lm, LocaleList.forLanguageTags("ar,de"), "ar,de");
            }
        });
        ((Button) findViewById(R.id.btn_config)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                startActivity(new Intent(MainActivity.this, ConfigActivity.class));
            }
        });
        update();
        Log.i(TAG, "onCreate");
    }

    @Override
    public void onConfigurationChanged(Configuration newConfig) {
        super.onConfigurationChanged(newConfig);
        Log.i(TAG, "onConfigurationChanged");
        update();
    }
}
