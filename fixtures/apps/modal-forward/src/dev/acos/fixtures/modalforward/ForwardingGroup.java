package dev.acos.fixtures.modalforward;

import android.content.Context;
import android.view.View;
import android.view.ViewGroup;

public class ForwardingGroup extends ViewGroup {
    private ViewGroup target;

    public ForwardingGroup(Context context) {
        super(context);
    }

    public void setTarget(ViewGroup target) {
        this.target = target;
    }

    @Override
    public int getChildCount() {
        return target == null ? 0 : target.getChildCount();
    }

    @Override
    public View getChildAt(int index) {
        return target == null ? null : target.getChildAt(index);
    }

    @Override
    public void addView(View child, int index, LayoutParams params) {
        if (target != null) {
            target.addView(child, index, params);
        } else {
            super.addView(child, index, params);
        }
    }

    @Override
    protected void onLayout(boolean changed, int l, int t, int r, int b) {
    }
}
