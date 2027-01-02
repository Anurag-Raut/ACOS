package dev.acos.fixtures.splitlab;

import android.app.Activity;
import android.content.pm.ActivityInfo;
import android.os.Bundle;
import android.util.Log;
import android.widget.LinearLayout;
import android.widget.TextView;

public class FeatureActivity extends Activity {
    private static final String TAG = "SplitLabFeature";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        String featureRes = getString(dev.acos.fixtures.splitlab.feature.R.string.feature_title);
        String splitName = "err";
        try {
            ActivityInfo ai = getPackageManager().getActivityInfo(getComponentName(), 0);
            splitName = String.valueOf(ai.splitName);
        } catch (Exception e) {
            splitName = "err:" + e.getClass().getSimpleName();
        }
        boolean isolatedCl = MainActivity.class.getClassLoader() != FeatureActivity.class.getClassLoader();

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setPadding(48, 48, 48, 48);

        TextView title = new TextView(this);
        title.setId(android.R.id.text1);
        title.setText("FEATURE_ACTIVITY_OK res=" + featureRes + " split=" + splitName + " isolated=" + isolatedCl);
        root.addView(title);

        setContentView(root);
        Log.i(TAG, "started res=" + featureRes + " split=" + splitName + " isolated=" + isolatedCl);
    }
}
