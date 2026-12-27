package dev.acos.fixtures.accountprobe;

import android.accounts.AbstractAccountAuthenticator;
import android.accounts.Account;
import android.accounts.AccountAuthenticatorResponse;
import android.accounts.AccountManager;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;

public class ProbeAuthenticator extends AbstractAccountAuthenticator {
    private final Context context;

    public ProbeAuthenticator(Context context) {
        super(context);
        this.context = context;
    }

    private static Bundle booleanResult(boolean value) {
        Bundle bundle = new Bundle();
        bundle.putBoolean(AccountManager.KEY_BOOLEAN_RESULT, value);
        return bundle;
    }

    @Override public Bundle editProperties(AccountAuthenticatorResponse response, String accountType) {
        Bundle bundle = new Bundle();
        bundle.putParcelable(AccountManager.KEY_INTENT, new Intent("dev.acos.fixtures.accountprobe.EDIT").setClass(context, MainActivity.class));
        return bundle;
    }

    @Override public Bundle addAccount(AccountAuthenticatorResponse response, String accountType,
            String authTokenType, String[] requiredFeatures, Bundle options) {
        Bundle bundle = new Bundle();
        Intent intent = new Intent("dev.acos.fixtures.accountprobe.ADD_ACCOUNT")
                .setClass(context, MainActivity.class);
        bundle.putParcelable(AccountManager.KEY_INTENT, intent);
        return bundle;
    }

    @Override public Bundle confirmCredentials(AccountAuthenticatorResponse response, Account account,
            Bundle options) {
        return booleanResult(true);
    }

    @Override public Bundle getAuthToken(AccountAuthenticatorResponse response, Account account,
            String authTokenType, Bundle options) {
        Bundle bundle = new Bundle();
        bundle.putString(AccountManager.KEY_ACCOUNT_NAME, account.name);
        bundle.putString(AccountManager.KEY_ACCOUNT_TYPE, account.type);
        bundle.putString(AccountManager.KEY_AUTHTOKEN, "tok-" + authTokenType);
        return bundle;
    }

    @Override public String getAuthTokenLabel(String authTokenType) {
        return "Probe Label";
    }

    @Override public Bundle updateCredentials(AccountAuthenticatorResponse response, Account account,
            String authTokenType, Bundle options) {
        return booleanResult(true);
    }

    @Override public Bundle hasFeatures(AccountAuthenticatorResponse response, Account account,
            String[] features) {
        return booleanResult(true);
    }

    @Override public Bundle isCredentialsUpdateSuggested(AccountAuthenticatorResponse response,
            Account account, String statusToken) {
        return booleanResult(false);
    }
}
