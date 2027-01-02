package dev.acos.fixtures.splitlab;

import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.os.Bundle;
import android.util.Log;
import android.widget.Button;
import android.widget.TextView;
import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

public class MainActivity extends Activity {
    private static final String TAG = "SplitLab";

    static {
        System.loadLibrary("splitjni");
    }

    private static native String nativeBanner();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.activity_main);

        String resGreeting = getString(R.string.split_greeting);
        String densityBanner = getString(R.string.density_banner);
        String localeBanner = getString(R.string.locale_banner);
        String assetLine = readAsset("split_note.txt");
        String jniLine = nativeBanner();

        ApplicationInfo appInfo = getApplicationInfo();
        String appSplits = appInfo.splitNames == null ? "null" : Arrays.toString(appInfo.splitNames);
        int dirCount = appInfo.splitSourceDirs == null ? 0 : appInfo.splitSourceDirs.length;

        String pkgSplits = "err";
        String pkgRevs = "err";
        String compSplit = "err";
        try {
            PackageInfo pi = getPackageManager().getPackageInfo(getPackageName(), 0);
            pkgSplits = pi.splitNames == null ? "null" : Arrays.toString(pi.splitNames);
            pkgRevs = pi.splitRevisionCodes == null ? "null" : Arrays.toString(pi.splitRevisionCodes);
        } catch (Exception e) {
            pkgSplits = "err:" + e.getClass().getSimpleName();
        }
        try {
            ActivityInfo ai = getPackageManager().getActivityInfo(
                    new ComponentName(getPackageName(), "dev.acos.fixtures.splitlab.FeatureActivity"),
                    0);
            compSplit = String.valueOf(ai.splitName);
        } catch (Exception e) {
            compSplit = "err:" + e.getClass().getSimpleName();
        }

        SharedPreferences prefs = getSharedPreferences("split_lab_prefs", MODE_PRIVATE);
        int boots = prefs.getInt("boots", 0) + 1;
        prefs.edit().putInt("boots", boots).commit();
        String token = prefs.getString("token", "none");

        TextView resView = findViewById(R.id.status_res);
        TextView assetView = findViewById(R.id.status_asset);
        TextView jniView = findViewById(R.id.status_jni);
        TextView splitsView = findViewById(R.id.status_splits);
        TextView compView = findViewById(R.id.status_comp);
        TextView prefView = findViewById(R.id.status_pref);

        resView.setText("res=" + resGreeting + " density=" + densityBanner + " locale=" + localeBanner);
        assetView.setText("asset=" + assetLine);
        jniView.setText("jni=" + jniLine);
        splitsView.setText("splits=" + appSplits + " dirs=" + dirCount + " revs=" + pkgRevs);
        compView.setText("feature_split=" + compSplit);
        prefView.setText("pref=" + token + " boots=" + boots);

        Log.i(TAG, "ready res=" + resGreeting + " asset=" + assetLine + " jni=" + jniLine
                + " appSplits=" + appSplits + " pkgSplits=" + pkgSplits + " revs=" + pkgRevs
                + " compSplit=" + compSplit + " pref=" + token + " boots=" + boots);

        Button saveBtn = findViewById(R.id.save_token);
        saveBtn.setOnClickListener(v -> {
            prefs.edit().putString("token", "PERSISTED_DATA_42").commit();
            prefView.setText("pref=PERSISTED_DATA_42 boots=" + boots);
            Log.i(TAG, "saved token=PERSISTED_DATA_42");
        });

        Button featureBtn = findViewById(R.id.open_feature);
        featureBtn.setOnClickListener(v -> {
            Intent intent = new Intent();
            intent.setComponent(new ComponentName(getPackageName(), "dev.acos.fixtures.splitlab.FeatureActivity"));
            startActivity(intent);
        });
    }

    private String readAsset(String name) {
        try (BufferedReader br = new BufferedReader(
                new InputStreamReader(getAssets().open(name), StandardCharsets.UTF_8))) {
            String line = br.readLine();
            return line == null ? "" : line.trim();
        } catch (Exception e) {
            return "ERR:" + e.getClass().getSimpleName();
        }
    }
}
