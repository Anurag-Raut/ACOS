package com.android.wallpaper.livepicker;

import android.app.Activity;
import android.app.WallpaperInfo;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.os.Bundle;
import android.service.wallpaper.WallpaperService;
import android.util.Log;
import android.view.View;
import android.widget.ArrayAdapter;
import android.widget.ListView;
import android.widget.TextView;

import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;

public class LiveWallpaperActivity extends Activity {
    private static final String TAG = "AcosLivePicker";
    private static final int REQUEST_PREVIEW = 100;

    private final List<WallpaperInfo> mInfos = new ArrayList<>();
    private final List<String> mLabels = new ArrayList<>();

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.live_wallpaper_list);
        findViewById(R.id.back_button).setOnClickListener(v -> {
            setResult(RESULT_CANCELED);
            Log.i(TAG, "chooser back result=RESULT_CANCELED");
            finish();
        });

        Intent query = new Intent(WallpaperService.SERVICE_INTERFACE);
        List<ResolveInfo> services = getPackageManager()
                .queryIntentServices(query, PackageManager.GET_META_DATA);
        if (services != null) {
            for (ResolveInfo ri : services) {
                try {
                    WallpaperInfo info = new WallpaperInfo(this, ri);
                    mInfos.add(info);
                    mLabels.add(String.valueOf(info.loadLabel(getPackageManager())));
                } catch (Exception e) {
                    Log.w(TAG, "chooser skipping wallpaper " + ri.serviceInfo, e);
                }
            }
        }
        List<Integer> order = new ArrayList<>();
        for (int i = 0; i < mInfos.size(); i++) {
            order.add(i);
        }
        Collections.sort(order, Comparator.comparing(i -> mLabels.get(i)));
        List<WallpaperInfo> sortedInfos = new ArrayList<>();
        List<String> sortedLabels = new ArrayList<>();
        for (int i : order) {
            sortedInfos.add(mInfos.get(i));
            sortedLabels.add(mLabels.get(i));
        }
        mInfos.clear();
        mInfos.addAll(sortedInfos);
        mLabels.clear();
        mLabels.addAll(sortedLabels);

        Log.i(TAG, "chooser created action="
                + (getIntent() != null ? String.valueOf(getIntent().getAction()) : "null")
                + " count=" + mInfos.size() + " labels=" + String.join(",", mLabels));
        ListView list = findViewById(R.id.wallpaper_list);
        TextView empty = findViewById(R.id.empty);
        list.setAdapter(new ArrayAdapter<>(this,
                android.R.layout.simple_list_item_1, mLabels));
        if (mInfos.isEmpty()) {
            empty.setVisibility(View.VISIBLE);
        }
        list.setOnItemClickListener((parent, view, position, id) -> {
            if (position < 0 || position >= mInfos.size()) {
                return;
            }
            WallpaperInfo info = mInfos.get(position);
            Log.i(TAG, "chooser selected package=" + info.getPackageName()
                    + " service=" + info.getServiceName());
            Intent preview = new Intent(this, LiveWallpaperPreview.class);
            preview.putExtra(LiveWallpaperPreview.EXTRA_LIVE_WALLPAPER_INFO, info);
            startActivityForResult(preview, REQUEST_PREVIEW);
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQUEST_PREVIEW) {
            Log.i(TAG, "chooser preview result=" + resultCode);
            if (resultCode == RESULT_OK) {
                setResult(RESULT_OK, data);
                finish();
            }
        }
    }
}
