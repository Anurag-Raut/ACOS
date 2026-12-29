package dev.acos.fixtures.accountprobe;

import android.accounts.Account;
import android.accounts.AccountManager;
import android.accounts.AccountManagerCallback;
import android.accounts.AccountManagerFuture;
import android.accounts.OnAccountsUpdateListener;
import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosAccountProbe";
    private static final String TYPE = "dev.acos.fixtures.accountprobe";
    private static final String NAME = "alice";
    private static final String RENAMED = "bob";

    private final StringBuilder out = new StringBuilder();
    private TextView report;
    private AccountManager am;
    private Handler handler;
    private Account account;

    private void line(String text) {
        Log.i(TAG, text);
        out.append(text).append('\n');
        runOnUiThread(() -> report.setText(out));
    }

    interface Probe { Object run() throws Throwable; }

    private void probe(String name, Probe p) {
        String r;
        try { r = "ok:" + p.run(); }
        catch (Throwable t) { r = "THROW:" + t.getClass().getName() + ":" + t.getMessage(); }
        line(name + " => " + r);
    }

    private void finish(String marker) {
        line(marker);
    }

    private abstract class Cb implements AccountManagerCallback<Bundle> {
        private final String label;
        Cb(String label) { this.label = label; }
        @Override public void run(AccountManagerFuture<Bundle> future) {
            try {
                onBundle(future.getResult());
            } catch (Throwable t) {
                line(label + " => THROW:" + t.getClass().getName() + ":" + t.getMessage());
                finish("DONE");
            }
        }
        abstract void onBundle(Bundle result) throws Throwable;
    }

    private void stepHasFeatures() {
        am.hasFeatures(account, new String[] {"f1"},
                future -> {
                    try {
                        line("hasFeatures => ok:" + future.getResult());
                    } catch (Throwable t) {
                        line("hasFeatures => THROW:" + t.getClass().getName() + ":" + t.getMessage());
                        finish("DONE");
                        return;
                    }
                    stepGetAuthToken();
                }, handler);
    }

    private void stepGetAuthToken() {
        am.getAuthToken(account, "oauth2", null, false, new Cb("getAuthToken") {
            @Override void onBundle(Bundle result) {
                line("getAuthToken => ok:" + result.getString(AccountManager.KEY_AUTHTOKEN)
                        + ":" + result.getString(AccountManager.KEY_ACCOUNT_NAME));
                line("peekGeneratedToken => ok:" + am.peekAuthToken(account, "oauth2"));
                stepConfirm();
            }
        }, handler);
    }

    private void stepConfirm() {
        am.confirmCredentials(account, null, null, new Cb("confirmCredentials") {
            @Override void onBundle(Bundle result) {
                line("confirmCredentials => ok:" + result.getBoolean(AccountManager.KEY_BOOLEAN_RESULT)
                        + ":last=" + (result.getLong(AccountManager.KEY_LAST_AUTHENTICATED_TIME, -1) > 0));
                stepUpdate();
            }
        }, handler);
    }

    private void stepUpdate() {
        am.updateCredentials(account, "oauth", null, null,
                new Cb("updateCredentials") {
            @Override void onBundle(Bundle result) {
                line("updateCredentials => ok:" + result.getBoolean(AccountManager.KEY_BOOLEAN_RESULT));
                stepAddAccount();
            }
        }, handler);
    }

    private void stepAddAccount() {
        am.addAccount(TYPE, "oauth", new String[] {"f1"}, null, null,
                new Cb("addAccount") {
            @Override void onBundle(Bundle result) {
                Intent intent = result.getParcelable(AccountManager.KEY_INTENT);
                line("addAccount => ok:" + (intent == null ? "null" : intent.getAction()));
                stepRename();
            }
        }, handler);
    }

    private void stepRename() {
        am.renameAccount(account, RENAMED, future -> {
            try {
                Account renamed = future.getResult();
                line("renameAccount => ok:" + renamed.name);
                account = renamed;
                line("renamedAccounts => ok:" + am.getAccountsByType(TYPE).length
                        + ":" + am.getAccountsByType(TYPE)[0].name);
                line("previousName => ok:" + am.getPreviousName(account));
                stepListener();
            } catch (Throwable t) {
                line("renameAccount => THROW:" + t.getClass().getName() + ":" + t.getMessage());
                finish("DONE");
            }
        }, handler);
    }

    private void stepListener() {
        OnAccountsUpdateListener listener = new OnAccountsUpdateListener() {
            @Override public void onAccountsUpdated(Account[] accounts) {
                line("listener => ok:" + accounts.length);
                am.removeOnAccountsUpdatedListener(this);
                probe("removeCarol", () -> am.removeAccountExplicitly(new Account("carol", TYPE)));
                probe("accountsAfterRemove", () -> am.getAccountsByType(TYPE).length);
                probe("visibilitySet", () -> am.setAccountVisibility(account, getPackageName(),
                        AccountManager.VISIBILITY_VISIBLE));
                probe("visibilityGet", () -> am.getAccountVisibility(account, getPackageName()));
                final Account[] byPackage = am.getAccountsByTypeForPackage(TYPE, getPackageName());
                line("byPackage => ok:" + byPackage.length);
                probe("passwordAfterRename", () -> am.getPassword(account));
                probe("tokenAfterRename", () -> am.peekAuthToken(account, "oauth2"));
                finish("DONE");
            }
        };
        am.addOnAccountsUpdatedListener(listener, handler, false);
        line("listenerRegistered => ok:true");
        probe("addCarol", () -> am.addAccountExplicitly(new Account("carol", TYPE), "pw2",
                null));
    }

    @Override protected void onCreate(Bundle b) {
        super.onCreate(b);
        setContentView(R.layout.main);
        report = (TextView) findViewById(R.id.report);
        am = AccountManager.get(this);
        handler = new Handler(Looper.getMainLooper());
        account = new Account(NAME, TYPE);
        for (Account existing : am.getAccountsByType(TYPE)) {
            if (RENAMED.equals(existing.name)) {
                final Account saved = existing;
                probe("restoredCount", () -> am.getAccountsByType(TYPE).length);
                probe("restoredAccount", () -> saved.name + ":" + saved.type);
                probe("restoredPassword", () -> am.getPassword(saved));
                probe("restoredUserData", () -> am.getUserData(saved, "k"));
                probe("restoredToken", () -> am.peekAuthToken(saved, "oauth2"));
                probe("restoredPrevious", () -> am.getPreviousName(saved));
                finish("DONE");
                return;
            }
        }

        Bundle extras = new Bundle();
        extras.putString("seed", "yes");
        probe("addAccount", () -> am.addAccountExplicitly(account, "pw", extras));
        probe("duplicateAdd", () -> am.addAccountExplicitly(account, "pw2", null));
        probe("getPassword", () -> am.getPassword(account));
        probe("seedUserData", () -> am.getUserData(account, "seed"));
        probe("setUserData", () -> {
            am.setUserData(account, "k", "v");
            return am.getUserData(account, "k");
        });
        probe("setAuthToken", () -> {
            am.setAuthToken(account, "oauth", "secret");
            return am.peekAuthToken(account, "oauth");
        });
        probe("invalidateAuthToken", () -> {
            am.invalidateAuthToken(TYPE, "secret");
            return am.peekAuthToken(account, "oauth");
        });
        probe("getAccountsByType", () -> am.getAccountsByType(TYPE).length + ":"
                + am.getAccountsByType(TYPE)[0].name);
        probe("getAuthenticatorTypes", () -> {
            int found = 0;
            for (android.accounts.AuthenticatorDescription d : am.getAuthenticatorTypes()) {
                if (TYPE.equals(d.type)) found++;
            }
            return found;
        });
        stepHasFeatures();
    }
}
