package dev.acos.fixtures.dragviews;

import android.app.Activity;
import android.content.ClipData;
import android.content.ClipDescription;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Point;
import android.os.Bundle;
import android.util.Log;
import android.view.DragEvent;
import android.view.MotionEvent;
import android.view.View;
import android.widget.Button;
import android.widget.TextView;

/**
 * Views drag-and-drop fixture: long press a source to start a real
 * View.startDragAndDrop, move over a target and release.
 *
 * Observable behaviour (tag "AcosDrag"):
 *  - long press drag_source starts a local drag with ClipData "drag-payload"
 *  - long press cancel_source starts the same drag, then calls
 *    cancelDragAndDrop() 350 ms later
 *  - the shadow is redrawn via updateDragShadow() 150 ms after start
 *  - drop_accept accepts on DROP and sets status "accepted: drag-payload"
 *  - drop_reject returns false on DROP and sets status "rejected: drag-payload"
 *  - a drop on a non-target sets status "cancelled"
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosDrag";

    private TextView status;
    private boolean sawDrop;
    private String dropText = "";
    private String acceptedText = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.status);
        Log.i(TAG, "onCreate");

        View root = findViewById(R.id.root);
        View source = findViewById(R.id.drag_source);
        View cancelSource = findViewById(R.id.cancel_source);
        View globalSource = findViewById(R.id.global_source);
        View accept = findViewById(R.id.drop_accept);
        View reject = findViewById(R.id.drop_reject);

        root.setOnDragListener(new View.OnDragListener() {
            @Override
            public boolean onDrag(View v, DragEvent event) {
                int action = event.getAction();
                if (action == DragEvent.ACTION_DRAG_STARTED) {
                    ClipDescription desc = event.getClipDescription();
                    String label = desc == null ? "null" : desc.getLabel().toString();
                    Log.i(TAG, "root started label=" + label
                            + " has_clip=" + (event.getClipData() != null)
                            + " local=" + event.getLocalState());
                } else if (action == DragEvent.ACTION_DROP) {
                    Log.i(TAG, "root drop");
                    return false;
                } else if (action == DragEvent.ACTION_DRAG_ENDED) {
                    boolean result = event.getResult();
                    sawDrop = false;
                    String text;
                    if (result) {
                        text = "accepted: " + acceptedText;
                    } else if (dropText.length() > 0) {
                        text = "rejected: " + dropText;
                    } else {
                        text = "cancelled";
                    }
                    dropText = "";
                    status.setText(text);
                    Log.i(TAG, "root ended result=" + result + " status=" + text);
                }
                return true;
            }
        });

        source.setOnLongClickListener(new View.OnLongClickListener() {
            @Override
            public boolean onLongClick(View v) {
                return startDrag(v, false, 0);
            }
        });
        source.setOnTouchListener(new View.OnTouchListener() {
            @Override
            public boolean onTouch(View v, MotionEvent event) {
                if (event.getAction() == MotionEvent.ACTION_CANCEL) {
                    Log.i(TAG, "source touch_cancel");
                }
                return false;
            }
        });

        cancelSource.setOnLongClickListener(new View.OnLongClickListener() {
            @Override
            public boolean onLongClick(View v) {
                return startDrag(v, true, 0);
            }
        });
        globalSource.setOnLongClickListener(new View.OnLongClickListener() {
            @Override
            public boolean onLongClick(View v) {
                return startDrag(v, false, View.DRAG_FLAG_GLOBAL);
            }
        });

        accept.setOnDragListener(new View.OnDragListener() {
            @Override
            public boolean onDrag(View v, DragEvent event) {
                int action = event.getAction();
                if (action == DragEvent.ACTION_DRAG_STARTED) {
                    ClipDescription desc = event.getClipDescription();
                    String label = desc == null ? "null" : desc.getLabel().toString();
                    Log.i(TAG, "accept started label=" + label
                            + " has_clip=" + (event.getClipData() != null)
                            + " local=" + event.getLocalState());
                } else if (action == DragEvent.ACTION_DRAG_ENTERED) {
                    Log.i(TAG, "accept entered");
                } else if (action == DragEvent.ACTION_DRAG_LOCATION) {
                    Log.i(TAG, "accept location x=" + Math.round(event.getX())
                            + " y=" + Math.round(event.getY()));
                } else if (action == DragEvent.ACTION_DROP) {
                    ClipData clip = event.getClipData();
                    String text = clip == null || clip.getItemCount() == 0
                            ? "null" : clip.getItemAt(0).getText().toString();
                    acceptedText = text;
                    Log.i(TAG, "accept drop text=" + text + " local=" + event.getLocalState());
                    return true;
                } else if (action == DragEvent.ACTION_DRAG_ENDED) {
                    Log.i(TAG, "accept ended result=" + event.getResult());
                }
                return true;
            }
        });

        reject.setOnDragListener(new View.OnDragListener() {
            @Override
            public boolean onDrag(View v, DragEvent event) {
                int action = event.getAction();
                if (action == DragEvent.ACTION_DRAG_STARTED) {
                    return true;
                } else if (action == DragEvent.ACTION_DROP) {
                    ClipData clip = event.getClipData();
                    String text = clip == null || clip.getItemCount() == 0
                            ? "null" : clip.getItemAt(0).getText().toString();
                    dropText = text;
                    Log.i(TAG, "reject drop text=" + text);
                    return false;
                }
                return true;
            }
        });
    }

    private boolean startDrag(View v, boolean cancelLater, int flags) {
        ClipData data = ClipData.newPlainText("drag-label", "drag-payload");
        View.DragShadowBuilder shadow = new CustomShadow();
        boolean ok = v.startDragAndDrop(data, shadow, "local-token", flags);
        if (flags != 0) {
            Log.i(TAG, "start global result=" + ok);
        } else {
            Log.i(TAG, "start result=" + ok);
        }
        if (ok) {
            if (cancelLater) {
                v.postDelayed(new Runnable() {
                    @Override
                    public void run() {
                        Log.i(TAG, "cancel_called");
                        v.cancelDragAndDrop();
                    }
                }, 350);
            } else {
                v.postDelayed(new Runnable() {
                    @Override
                    public void run() {
                        v.updateDragShadow(shadow);
                        Log.i(TAG, "shadow_updated");
                    }
                }, 150);
            }
        }
        return ok;
    }

    private static class CustomShadow extends View.DragShadowBuilder {
        private static final int W = 180;
        private static final int H = 140;

        CustomShadow() {
            super();
        }

        @Override
        public void onProvideShadowMetrics(Point size, Point touch) {
            size.set(W, H);
            touch.set(W / 2, H / 2);
        }

        @Override
        public void onDrawShadow(Canvas canvas) {
            Paint paint = new Paint();
            paint.setColor(Color.CYAN);
            canvas.drawRect(0, 0, W, H, paint);
        }
    }
}
