package dev.acos.fixtures.startflags;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.util.Log;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

public class MainActivity extends Activity {
    private static final String TAG = "AcosStartFlags";
    private static final int GRANT_FLAGS = 0x1 | 0x2 | 0x40 | 0x80;

    public static final String ACTION_PRIORITY = "dev.acos.fixtures.startflags.ACTION_PRIORITY";
    public static final String ACTION_TIE = "dev.acos.fixtures.startflags.ACTION_TIE";

    public static int userLeaveHints;

    private TextView status;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        ((Button) findViewById(R.id.only_if_needed)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent self = new Intent(MainActivity.this, MainActivity.class);
                boolean started = startActivityIfNeeded(self, -1);
                String line = "ACOSPROBE only-if-needed started=" + started;
                Log.i(TAG, line);
                status.setText(line);
            }
        });
        ((Button) findViewById(R.id.start_detail)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                Intent detail = new Intent(MainActivity.this, DetailActivity.class);
                detail.setData(Uri.parse("content://dev.acos.fixtures.startflags/doc"));
                detail.addFlags(GRANT_FLAGS);
                startActivity(detail);
            }
        });

        flagButton(R.id.flag_no_animation, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "NO_ANIMATION", 0x0001_0000));
            }
        });
        flagButton(R.id.flag_no_user_action, new Launch() {
            @Override
            public void run() {
                userLeaveHints = 0;
                startActivity(probe(FlagActivity.class, "NO_USER_ACTION", 0x0004_0000));
            }
        });
        flagButton(R.id.flag_user_action_control, new Launch() {
            @Override
            public void run() {
                userLeaveHints = 0;
                startActivity(probe(FlagActivity.class, "USER_ACTION_CONTROL", 0));
            }
        });
        flagButton(R.id.flag_plain, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "PLAIN", 0x0000_013c));
            }
        });
        flagButton(R.id.flag_exclude_recents, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "EXCLUDE_FROM_RECENTS", 0x0080_0000));
            }
        });
        flagButton(R.id.flag_previous_is_top, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "PREVIOUS_IS_TOP", 0x0100_0000));
            }
        });
        flagButton(R.id.flag_new_document, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(DocActivity.class, "NEW_DOCUMENT",
                        FlagActivity.NEW_TASK | FlagActivity.NEW_DOCUMENT);
                intent.setData(Uri.parse("content://dev.acos.fixtures.startflags/doc"));
                intent.putExtra(FlagActivity.EXTRA_STEP, "reuse_doc");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_retain_recents, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(FlagActivity.class, "RETAIN_IN_RECENTS",
                        FlagActivity.NEW_TASK | FlagActivity.NEW_DOCUMENT
                                | FlagActivity.RETAIN_IN_RECENTS);
                intent.setData(Uri.parse("content://dev.acos.fixtures.startflags/retain"));
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_task_on_home, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "TASK_ON_HOME", 0x1000_4000));
            }
        });
        flagButton(R.id.flag_launch_adjacent, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "LAUNCH_ADJACENT", 0x1000_1000));
            }
        });
        flagButton(R.id.flag_brought_to_front, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(TaskAActivity.class, "TASK_A", FlagActivity.NEW_TASK);
                intent.putExtra(FlagActivity.EXTRA_STEP, "start_task_b");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_launched_from_history, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "LAUNCHED_FROM_HISTORY", 0x0010_0000));
            }
        });
        flagButton(R.id.flag_match_external, new Launch() {
            @Override
            public void run() {
                startActivity(probe(FlagActivity.class, "MATCH_EXTERNAL", 0x0000_0800));
            }
        });
        flagButton(R.id.flag_require_non_browser, new Launch() {
            @Override
            public void run() {
                Intent intent = new Intent(Intent.ACTION_VIEW,
                        Uri.parse("https://browser-only.invalid/x"));
                intent.addFlags(0x0000_0400);
                try {
                    startActivity(intent);
                } catch (ActivityNotFoundException e) {
                    resultScreen("REQUIRE_NON_BROWSER", "not-found");
                }
            }
        });
        flagButton(R.id.flag_require_non_browser_deeplink, new Launch() {
            @Override
            public void run() {
                Intent intent = new Intent(Intent.ACTION_VIEW,
                        Uri.parse("https://example.com/deep"));
                intent.addFlags(0x0000_0400);
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_require_default, new Launch() {
            @Override
            public void run() {
                Intent intent = new Intent(ACTION_PRIORITY);
                intent.addCategory(Intent.CATEGORY_DEFAULT);
                intent.addFlags(0x0000_0200);
                try {
                    startActivity(intent);
                } catch (ActivityNotFoundException e) {
                    resultScreen("REQUIRE_DEFAULT", "not-found");
                }
            }
        });
        flagButton(R.id.flag_require_default_tie, new Launch() {
            @Override
            public void run() {
                Intent intent = new Intent(ACTION_TIE);
                intent.addCategory(Intent.CATEGORY_DEFAULT);
                intent.addFlags(0x0000_0200);
                try {
                    startActivity(intent);
                } catch (ActivityNotFoundException e) {
                    resultScreen("REQUIRE_DEFAULT_TIE", "not-found");
                }
            }
        });
        flagButton(R.id.flag_reorder, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(ReorderAActivity.class, "REORDER_A", 0);
                intent.putExtra(FlagActivity.EXTRA_STEP, "start_reorder_b");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_no_history, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(FlagActivity.class, "NO_HISTORY",
                        FlagActivity.NO_HISTORY);
                intent.putExtra(FlagActivity.EXTRA_STEP, "start_child");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_manifest_no_history, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(ManifestNoHistoryActivity.class,
                        "MANIFEST_NO_HISTORY", 0);
                intent.putExtra(FlagActivity.EXTRA_STEP, "start_child");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_manifest_excluded, new Launch() {
            @Override
            public void run() {
                startActivity(probe(ManifestExcludedActivity.class, "MANIFEST_EXCLUDE", 0));
            }
        });
        flagButton(R.id.flag_manifest_doc, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(ManifestDocActivity.class, "MANIFEST_DOC", 0);
                intent.setData(Uri.parse("content://dev.acos.fixtures.startflags/manifest"));
                intent.putExtra(FlagActivity.EXTRA_STEP, "reuse_doc");
                startActivity(intent);
            }
        });
        flagButton(R.id.flag_forward_result, new Launch() {
            @Override
            public void run() {
                Intent intent = probe(ForwardProxyActivity.class, "FORWARD_PROXY", 0);
                intent.putExtra(FlagActivity.EXTRA_STEP, "finish_self");
                startActivityForResult(intent, 77);
            }
        });
        flagButton(R.id.flag_app_tasks, new Launch() {
            @Override
            public void run() {
                startActivity(probe(AppTaskProbeActivity.class, "APP_TASK", 0));
            }
        });
    }

    private interface Launch {
        void run();
    }

    private void flagButton(int id, final Launch launch) {
        ((Button) findViewById(id)).setOnClickListener(new View.OnClickListener() {
            @Override
            public void onClick(View v) {
                launch.run();
            }
        });
    }

    private Intent probe(Class<?> cls, String label, int flags) {
        Intent intent = new Intent(this, cls);
        intent.putExtra(FlagActivity.EXTRA_LABEL, label);
        intent.addFlags(flags);
        return intent;
    }

    private void resultScreen(String label, String result) {
        Intent intent = probe(FlagActivity.class, label, 0);
        intent.putExtra(FlagActivity.EXTRA_RESULT, result);
        startActivity(intent);
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        userLeaveHints++;
        Log.i(TAG, "ACOSFLAGS main onUserLeaveHint count=" + userLeaveHints);
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        String uri = data == null ? "null" : String.valueOf(data.getDataString());
        if (requestCode == 77) {
            String line = "ACOSFLAGS forward-result request=" + requestCode
                    + " result=" + resultCode + " data=" + uri;
            Log.i(TAG, line);
            status.setText(line);
        } else {
            Log.i(TAG, "ACOSFLAGS result request=" + requestCode
                    + " result=" + resultCode + " data=" + uri);
        }
    }
}
