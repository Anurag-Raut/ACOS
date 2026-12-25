package dev.acos.fixtures.startflags;

import android.content.Intent;

public class ForwardProxyActivity extends FlagActivity {
    @Override
    protected String defaultLabel() {
        return "FORWARD_PROXY";
    }

    @Override
    protected void afterCreate() {
        Intent target = new Intent(this, ForwardTargetActivity.class);
        target.putExtra(EXTRA_LABEL, "FORWARD_TARGET");
        target.putExtra(EXTRA_STEP, "finish_result");
        target.addFlags(FORWARD_RESULT);
        startActivity(target);
    }
}
