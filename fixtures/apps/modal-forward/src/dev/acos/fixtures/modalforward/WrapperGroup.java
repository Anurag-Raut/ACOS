package dev.acos.fixtures.modalforward;

import android.content.Context;
import android.view.View;
import android.view.ViewGroup;
import android.widget.FrameLayout;

public class WrapperGroup extends ViewGroup {
    private final FrameLayout inner = new FrameLayout(getContext());

    public WrapperGroup(Context context) {
        super(context);
        super.addView(inner);
    }

    public void addInner(View child) {
        inner.addView(child);
    }

    @Override
    public int getChildCount() {
        return inner.getChildCount();
    }

    @Override
    public View getChildAt(int index) {
        return inner.getChildAt(index);
    }

    @Override
    protected void onMeasure(int widthSpec, int heightSpec) {
        inner.measure(widthSpec, heightSpec);
        setMeasuredDimension(inner.getMeasuredWidth(), inner.getMeasuredHeight());
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        inner.layout(0, 0, inner.getMeasuredWidth(), inner.getMeasuredHeight());
    }
}
