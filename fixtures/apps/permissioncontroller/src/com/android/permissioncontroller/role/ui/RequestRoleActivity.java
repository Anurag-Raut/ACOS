package com.android.permissioncontroller.role.ui;

import android.app.Activity;
import android.os.Bundle;

/**
 * Role request with no user-visible role selector: answers RESULT_CANCELED,
 * the result Android returns when the user declines the role.
 */
public class RequestRoleActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setResult(RESULT_CANCELED);
        finish();
    }
}
