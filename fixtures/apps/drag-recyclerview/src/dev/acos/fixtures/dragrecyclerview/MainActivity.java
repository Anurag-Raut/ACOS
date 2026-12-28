package dev.acos.fixtures.dragrecyclerview;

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
import android.view.ViewGroup;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.recyclerview.widget.LinearLayoutManager;
import androidx.recyclerview.widget.RecyclerView;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * RecyclerView drag-and-drop fixture: long press the alpha row to start a real
 * View.startDragAndDrop, then move across rows and release.
 *
 * Observable behaviour (tag "AcosRvDrag"):
 *  - long press alpha starts a drag with ClipData "rv-payload" and local state
 *    "rv-token"
 *  - dropping on gamma accepts and reorders the rows to beta, gamma, alpha
 *  - dropping on beta returns false and sets status "rv rejected: rv-payload"
 *  - dropping on the empty list area sets status "rv cancelled"
 */
public class MainActivity extends Activity {
    private static final String TAG = "AcosRvDrag";

    private TextView status;
    private RecyclerView list;
    private RowAdapter adapter;
    private String acceptedText = "";
    private String dropText = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.main);
        status = (TextView) findViewById(R.id.rv_status);
        list = new RecyclerView(this);
        FrameLayout holder = (FrameLayout) findViewById(R.id.rv_list);
        holder.addView(list, new FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT));
        list.setLayoutManager(new LinearLayoutManager(this));
        adapter = new RowAdapter(new ArrayList<>(Arrays.asList("alpha", "beta", "gamma")));
        list.setAdapter(adapter);

        LinearLayout root = (LinearLayout) findViewById(R.id.rv_root);
        root.setOnDragListener(new View.OnDragListener() {
            @Override
            public boolean onDrag(View v, DragEvent event) {
                int action = event.getAction();
                if (action == DragEvent.ACTION_DRAG_STARTED) {
                    ClipDescription desc = event.getClipDescription();
                    String label = desc == null ? "null" : desc.getLabel().toString();
                    Log.i(TAG, "rv started label=" + label
                            + " has_clip=" + (event.getClipData() != null)
                            + " local=" + event.getLocalState());
                } else if (action == DragEvent.ACTION_DROP) {
                    Log.i(TAG, "root drop");
                    return false;
                } else if (action == DragEvent.ACTION_DRAG_ENDED) {
                    boolean result = event.getResult();
                    String text;
                    if (result) {
                        text = "rv accepted: " + acceptedText;
                    } else if (dropText.length() > 0) {
                        text = "rv rejected: " + dropText;
                    } else {
                        text = "rv cancelled";
                    }
                    dropText = "";
                    status.setText(text);
                    Log.i(TAG, "rv ended result=" + result + " status=" + text);
                }
                return true;
            }
        });
    }

    private boolean startDrag(View v) {
        ClipData data = ClipData.newPlainText("rv-label", "rv-payload");
        boolean ok = v.startDragAndDrop(data, new Shadow(), "rv-token", 0);
        Log.i(TAG, "start result=" + ok);
        return ok;
    }

    private void acceptDrop(String label, String text) {
        acceptedText = text;
        Log.i(TAG, "row drop target=" + label + " text=" + text + " local=rv-token");
        List<String> items = new ArrayList<>(Arrays.asList("beta", "gamma", "alpha"));
        adapter.setItems(items);
        Log.i(TAG, "items=beta,gamma,alpha");
    }

    private final class RowAdapter extends RecyclerView.Adapter<RowHolder> {
        private List<String> items;

        RowAdapter(List<String> items) {
            this.items = items;
        }

        void setItems(List<String> items) {
            this.items = items;
            notifyDataSetChanged();
        }

        @NonNull
        @Override
        public RowHolder onCreateViewHolder(@NonNull ViewGroup parent, int viewType) {
            TextView view = new TextView(parent.getContext());
            view.setLayoutParams(new RecyclerView.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT, dp(160)));
            view.setGravity(android.view.Gravity.CENTER);
            view.setTextSize(24);
            view.setTextColor(Color.BLACK);
            return new RowHolder(view);
        }

        @Override
        public void onBindViewHolder(@NonNull RowHolder holder, int position) {
            final String label = items.get(position);
            final TextView view = holder.text;
            view.setText(label);
            view.setBackgroundColor(colorFor(label));
            view.setOnLongClickListener(new View.OnLongClickListener() {
                @Override
                public boolean onLongClick(View v) {
                    if (!"alpha".equals(label)) {
                        return false;
                    }
                    return startDrag(v);
                }
            });
            view.setOnTouchListener(new View.OnTouchListener() {
                @Override
                public boolean onTouch(View v, MotionEvent event) {
                    if (event.getAction() == MotionEvent.ACTION_CANCEL) {
                        Log.i(TAG, "source touch_cancel");
                    }
                    return false;
                }
            });
            view.setOnDragListener(new View.OnDragListener() {
                @Override
                public boolean onDrag(View v, DragEvent event) {
                    int action = event.getAction();
                    if (action == DragEvent.ACTION_DRAG_STARTED) {
                        ClipDescription desc = event.getClipDescription();
                        String clipLabel = desc == null ? "null" : desc.getLabel().toString();
                        Log.i(TAG, "row started target=" + label + " label=" + clipLabel
                                + " has_clip=" + (event.getClipData() != null)
                                + " local=" + event.getLocalState());
                    } else if (action == DragEvent.ACTION_DRAG_ENTERED) {
                        Log.i(TAG, "row entered target=" + label);
                    } else if (action == DragEvent.ACTION_DROP) {
                        ClipData clip = event.getClipData();
                        String text = clip == null || clip.getItemCount() == 0
                                ? "null" : clip.getItemAt(0).getText().toString();
                        if ("gamma".equals(label)) {
                            acceptDrop(label, text);
                            return true;
                        }
                        if ("beta".equals(label)) {
                            dropText = text;
                            Log.i(TAG, "row reject target=" + label + " text=" + text);
                        }
                        return false;
                    }
                    return true;
                }
            });
        }

        @Override
        public int getItemCount() {
            return items.size();
        }

        private int colorFor(String label) {
            if ("alpha".equals(label)) {
                return 0xffffe8a3;
            }
            if ("beta".equals(label)) {
                return 0xfff0b8b8;
            }
            return 0xffb8f0b8;
        }
    }

    private static final class RowHolder extends RecyclerView.ViewHolder {
        final TextView text;

        RowHolder(TextView text) {
            super(text);
            this.text = text;
        }
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private static class Shadow extends View.DragShadowBuilder {
        private static final int W = 180;
        private static final int H = 140;

        Shadow() {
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
