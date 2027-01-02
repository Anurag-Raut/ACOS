package com.android.webview.chromium;

import android.graphics.Bitmap;
import android.webkit.WebBackForwardList;
import android.webkit.WebHistoryItem;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

final class AcosWebBackForwardList extends WebBackForwardList {
    static final class AcosWebHistoryItem extends WebHistoryItem {
        private final int mId;
        private final String mUrl;
        private final String mTitle;
        private final String mOriginalUrl;
        private final Bitmap mFavicon;

        AcosWebHistoryItem(int id, String url, String title, String originalUrl,
                Bitmap favicon) {
            mOriginalUrl = originalUrl;
            mId = id;
            mUrl = url;
            mTitle = title;
            mFavicon = favicon;
        }

        public int getId() {
            return mId;
        }

        @Override
        public String getUrl() {
            return mUrl;
        }

        @Override
        public String getOriginalUrl() {
            return mOriginalUrl;
        }

        @Override
        public String getTitle() {
            return mTitle;
        }

        @Override
        public Bitmap getFavicon() {
            return mFavicon;
        }

        @Override
        protected WebHistoryItem clone() {
            return this;
        }
    }

    private final List<WebHistoryItem> mItems;
    private final int mIndex;

    AcosWebBackForwardList(List<WebHistoryItem> items, int index) {
        mItems = Collections.unmodifiableList(new ArrayList<>(items));
        mIndex = index;
    }

    @Override
    public WebHistoryItem getCurrentItem() {
        return getItemAtIndex(mIndex);
    }

    @Override
    public int getCurrentIndex() {
        return mIndex;
    }

    @Override
    public WebHistoryItem getItemAtIndex(int index) {
        if (index < 0 || index >= mItems.size()) {
            return null;
        }
        return mItems.get(index);
    }

    @Override
    public int getSize() {
        return mItems.size();
    }

    @Override
    protected WebBackForwardList clone() {
        return this;
    }
}
