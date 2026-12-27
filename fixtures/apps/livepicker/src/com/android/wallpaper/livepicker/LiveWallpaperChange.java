package com.android.wallpaper.livepicker;

import android.app.WallpaperInfo;
import android.app.WallpaperManager;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.service.wallpaper.WallpaperService;
import android.util.Log;

import java.util.List;

public class LiveWallpaperChange extends LiveWallpaperPreview {
    private static final String TAG = "AcosLivePicker";

    @Override
    protected void init() {
        Intent intent = getIntent();
        ComponentName component = intent != null
                ? intent.getParcelableExtra(WallpaperManager.EXTRA_LIVE_WALLPAPER_COMPONENT)
                : null;
        if (component == null) {
            Log.w(TAG, "change missing LIVE_WALLPAPER_COMPONENT extra");
            finish();
            return;
        }
        WallpaperInfo info = findWallpaperInfo(this, component);
        if (info == null) {
            Log.w(TAG, "change not a live wallpaper: " + component.flattenToShortString());
            finish();
            return;
        }
        initUI(info);
    }

    static WallpaperInfo findWallpaperInfo(Context context, ComponentName component) {
        Intent query = new Intent(WallpaperService.SERVICE_INTERFACE);
        query.setPackage(component.getPackageName());
        List<ResolveInfo> list = context.getPackageManager()
                .queryIntentServices(query, PackageManager.GET_META_DATA);
        if (list == null) {
            return null;
        }
        for (ResolveInfo ri : list) {
            if (ri.serviceInfo != null
                    && ri.serviceInfo.name != null
                    && ri.serviceInfo.name.equals(component.getClassName())) {
                try {
                    return new WallpaperInfo(context, ri);
                } catch (Exception e) {
                    Log.w(TAG, "change bad wallpaper metadata: " + component.flattenToShortString(), e);
                    return null;
                }
            }
        }
        return null;
    }
}
