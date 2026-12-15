package dev.acos.art;

import android.view.View;
import android.view.ViewGroup;
import android.view.ViewParent;

final class ViewChildren {
    private static final int MAX_DEPTH = 256;

    private ViewChildren() {
    }

    static View childAt(ViewGroup parent, int index) {
        View child;
        try {
            child = parent.getChildAt(index);
        } catch (Throwable ignored) {
            return null;
        }
        if (child == null) return null;
        try {
            ViewParent p = child.getParent();
            int hops = 0;
            while (p != null && hops++ < MAX_DEPTH) {
                if (p == parent) return child;
                if (!(p instanceof View)) return null;
                p = ((View) p).getParent();
            }
        } catch (Throwable ignored) {
        }
        return null;
    }
}
