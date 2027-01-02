package dev.acos.fixtures.textinput;

import android.app.Activity;
import android.os.Bundle;
import android.text.SpannableString;
import android.text.Spanned;
import android.text.style.URLSpan;
import android.util.Log;
import android.view.ViewTreeObserver;
import android.widget.ScrollView;
import android.widget.TextView;

public class LongTextActivity extends Activity {
    static final String TAG = "AcosLongText";
    static final String ACTION_LONG_TEXT = "dev.acos.fixtures.textinput.ACTION_LONG_TEXT";

    private ScrollView scroll;
    private TextView body;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        setContentView(R.layout.long_text);
        scroll = (ScrollView) findViewById(R.id.long_scroll);
        body = (TextView) findViewById(R.id.long_text);
        String p1 = "Paragraph one explains how a long text view is drawn and measured. "
                + "The framework breaks the text into lines and keeps a layout object that knows "
                + "every line edge and character position. Scrolling moves the text while the "
                + "ancestor clip keeps only the visible part.";
        String p2Before = "Paragraph two contains two links. The first link wraps over two separate "
                + "lines: ";
        String link1 = "https://example.com/notes/text-boxes";
        String p2Mid = " and the second link is shorter: ";
        String link2 = "Live view docs";
        String p2After = ". Some more words follow the links so the paragraph mixes ordinary text "
                + "with clickable spans. The layout gives a separate box for each line a link uses "
                + "and includes the target URL for a URL span. A link box sits above its paragraph "
                + "box, and the paragraph box sits above the whole text view.";
        String p3 = "هذا نص عربي طويل يمتد على عدة أسطر لفحص اتجاه الكتابة من اليمين إلى اليسار "
                + "ومحاذاة الصناديق مع الكلمات المرسومة على الشاشة. يجب أن يحسب التخطيط حدود "
                + "كل سطر واتجاه الفقرة بدقة، وأن يقص الصناديق على الجزء الظاهر فقط. "
                + "هذه الفقرة تظهر في الجزء السفلي من الشاشة بعد التمرير.";
        String text = p1 + "\n\n" + p2Before + link1 + p2Mid + link2 + p2After + "\n\n" + p3;
        SpannableString value = new SpannableString(text);
        int link1Start = p1.length() + 2 + p2Before.length();
        int link1End = link1Start + link1.length();
        int link2Start = link1End + p2Mid.length();
        int link2End = link2Start + link2.length();
        value.setSpan(new URLSpan(link1), link1Start, link1End, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        value.setSpan(new URLSpan("https://example.com/live-view"), link2Start, link2End,
                Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        body.setText(value);
        scroll.getViewTreeObserver().addOnGlobalLayoutListener(
                new ViewTreeObserver.OnGlobalLayoutListener() {
                    private boolean applied;

                    @Override
                    public void onGlobalLayout() {
                        if (applied) return;
                        applied = true;
                        int max = Math.max(0, body.getHeight() - scroll.getHeight());
                        int offset = max;
                        scroll.scrollTo(0, offset);
                        Log.i(TAG, "scrolled offset=" + offset + " max=" + max
                                + " text_h=" + body.getHeight() + " view_h=" + scroll.getHeight());
                        scroll.getViewTreeObserver().removeOnGlobalLayoutListener(this);
                    }
                });
    }
}
