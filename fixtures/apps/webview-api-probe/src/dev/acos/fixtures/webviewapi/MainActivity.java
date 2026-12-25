package dev.acos.fixtures.webviewapi;

import android.app.Activity;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Message;
import android.util.Log;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.ConsoleMessage;
import android.webkit.JavascriptInterface;
import android.webkit.JsResult;
import android.webkit.WebBackForwardList;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import java.io.ByteArrayInputStream;
import java.io.File;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;

/** WebView calls and callbacks that apps depend on, one arm per scenario. */
public final class MainActivity extends Activity {
    private static final String BASE = "https://cards.example.invalid/";

    private final Handler ui = new Handler(Looper.getMainLooper());
    private final StringBuilder log = new StringBuilder();
    private TextView status;
    private LinearLayout root;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        status = new TextView(this);
        status.setId(R.id.status);
        status.setTextSize(10);
        root.addView(status, new LinearLayout.LayoutParams(-1, -2));
        setContentView(root);
        String arm = getIntent().getStringExtra("arm");
        say("arm " + arm);
        switch (arm == null ? "" : arm) {
            case "card":
                openCard(1);
                break;
            case "fit":
                fit();
                break;
            case "dialogs":
                dialogs();
                break;
            case "keys":
                keys();
                break;
            default:
                api();
        }
    }

    private void say(String line) {
        ui.post(() -> {
            Log.i("WVApi", line);
            log.append(line).append('\n');
            status.setText(log.toString());
        });
    }

    private WebView page(int height) {
        WebView view = new WebView(this);
        view.getSettings().setJavaScriptEnabled(true);
        root.addView(view, new LinearLayout.LayoutParams(-1, height));
        return view;
    }

    // -- card: a view that takes its height from getContentHeight() ----------

    /** Reads the page height in overridden draw calls, as card and mail apps do. */
    private final class Card extends FrameLayout {
        private final int number;
        private final WebView web;
        private boolean ready;
        private boolean reported;

        Card(Context context, int number) {
            super(context);
            this.number = number;
            web = new WebView(context) {
                @Override
                public void invalidate() {
                    super.invalidate();
                    check();
                }

                @Override
                public void postInvalidateOnAnimation() {
                    super.postInvalidateOnAnimation();
                    check();
                }

                @Override
                protected void onDraw(Canvas canvas) {
                    super.onDraw(canvas);
                    check();
                }
            };
            web.getSettings().setBlockNetworkLoads(true);
            web.setWebViewClient(new WebViewClient() {
                @Override
                public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                    return true;
                }

                @Override
                public WebResourceResponse shouldInterceptRequest(
                        WebView view, WebResourceRequest request) {
                    if (!"/dot.svg".equals(request.getUrl().getPath())) {
                        return null;
                    }
                    say("card " + number + " image " + request.getUrl());
                    return new WebResourceResponse("image/svg+xml", "utf-8",
                            new ByteArrayInputStream(("<svg xmlns='http://www.w3.org/2000/svg'"
                                    + " width='40' height='40'><rect width='40' height='40'/></svg>")
                                    .getBytes(StandardCharsets.UTF_8)));
                }

                @Override
                public void onPageCommitVisible(WebView view, String url) {
                    say("card " + number + " visible " + url);
                }

                @Override
                public void onPageFinished(WebView view, String url) {
                    view.postVisualStateCallback(number, new WebView.VisualStateCallback() {
                        @Override
                        public void onComplete(long id) {
                            say("card " + id + " drawn");
                        }
                    });
                }
            });
            ready = true;
            addView(web);
            web.loadDataWithBaseURL(BASE, "<!doctype html><body style='margin:0'>"
                    + "<div style='height:200px'>card " + number + "</div>"
                    + "<img src='dot.svg' style='display:block'></body>",
                    "text/html", "utf-8", null);
        }

        private void check() {
            if (!ready || web.getContentHeight() <= 0) {
                return;
            }
            requestLayout();
            if (!reported && web.getContentHeight() == 240 && getHeight() == pixels()) {
                reported = true;
                say("card " + number + " height " + web.getContentHeight() + " fits");
            }
        }

        private int pixels() {
            return Math.round(web.getContentHeight() * web.getScale());
        }

        @Override
        protected void onMeasure(int widthSpec, int heightSpec) {
            int width = MeasureSpec.getSize(widthSpec);
            int height = pixels();
            web.measure(MeasureSpec.makeMeasureSpec(width, MeasureSpec.EXACTLY),
                    MeasureSpec.makeMeasureSpec(height, MeasureSpec.EXACTLY));
            setMeasuredDimension(width, height);
        }

        void release() {
            web.stopLoading();
            removeView(web);
            web.destroy();
        }
    }

    private void openCard(int number) {
        Card card = new Card(this, number);
        root.addView(card, new LinearLayout.LayoutParams(-1, -2));
        if (number < 3) {
            ui.postDelayed(() -> {
                root.removeView(card);
                card.release();
                say("card " + number + " closed");
                openCard(number + 1);
            }, 2500);
        }
    }

    // -- fit: wrap_content in a ScrollView, and a WebView that is never shown --

    private void fit() {
        ScrollView scroll = new ScrollView(this);
        WebView view = new WebView(this);
        view.setWebViewClient(new WebViewClient());
        scroll.addView(view, new ViewGroup.LayoutParams(-1, -2));
        root.addView(scroll, new LinearLayout.LayoutParams(-1, 900));
        view.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) ->
                say("fit height " + Math.round((b - t) / getResources().getDisplayMetrics().density)));
        view.loadData("<!doctype html><body style='margin:0'><div style='height:500px'>tall page</div>",
                "text/html", "utf-8");

        WebView hidden = new WebView(this);
        hidden.getSettings().setJavaScriptEnabled(true);
        hidden.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView page, String url) {
                page.evaluateJavascript("document.title", title -> say("detached title " + title));
            }
        });
        hidden.loadDataWithBaseURL(BASE, "<title>off screen</title>", "text/html", "utf-8", null);
    }

    // -- dialogs --------------------------------------------------------------

    private void dialogs() {
        WebView view = page(700);
        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onJsAlert(WebView page, String url, String message, JsResult result) {
                say("app alert " + message + " from " + url);
                result.confirm();
                return true;
            }
        });
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<button onclick=\"out.textContent='confirm '+confirm('Delete it?')\">Ask confirm</button><br>"
                + "<button onclick=\"out.textContent='prompt '+prompt('Your name?','Ada')\">Ask prompt</button><br>"
                + "<button onclick=\"alert('hello');out.textContent='alert done'\">Show alert</button>"
                + "<div id=out>nothing yet</div></body>", "text/html", "utf-8", null);
    }

    // -- keys -----------------------------------------------------------------

    private void keys() {
        WebView view = page(700);
        view.setOnKeyListener((v, code, event) -> {
            if (code == KeyEvent.KEYCODE_BACK && event.getAction() == KeyEvent.ACTION_UP) {
                say("back reached the key listener");
                return true;
            }
            return code == KeyEvent.KEYCODE_BACK;
        });
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<input id=i autofocus oninput=\"out.textContent='value '+i.value\""
                + " onkeydown=\"if(event.key=='Enter')out.textContent='enter '+i.value\">"
                + "<div id=out>no key yet</div></body>", "text/html", "utf-8", null);
        view.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView page, String url) {
                page.requestFocus();
                for (int code : new int[] {KeyEvent.KEYCODE_A, KeyEvent.KEYCODE_7}) {
                    page.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, code));
                    page.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, code));
                }
                say("keys ready");
            }
        });
    }

    // -- api ------------------------------------------------------------------

    private final class Bridge {
        @JavascriptInterface
        public boolean no() {
            return false;
        }

        @JavascriptInterface
        public int seven() {
            return 7;
        }

        @JavascriptInterface
        public String text(String value, boolean flag) {
            return value + flag;
        }

        @JavascriptInterface
        public String join(String[] values) {
            return String.join("+", values);
        }

        @JavascriptInterface
        public void nothing() {}

        @JavascriptInterface
        public String title() throws Exception {
            java.util.concurrent.FutureTask<String> read =
                    new java.util.concurrent.FutureTask<>(() -> api.canGoBack() + ":" + api.getTitle());
            ui.post(read);
            return read.get();
        }
    }

    private WebView api;
    private final ArrayDeque<Runnable> steps = new ArrayDeque<>();
    private Runnable onFinished;

    private void next() {
        Runnable step = steps.poll();
        if (step == null) {
            say("api done");
            return;
        }
        try {
            step.run();
        } catch (Throwable t) {
            say("api FAILED " + t);
        }
    }

    private void load(String path, String html, Runnable then) {
        onFinished = then;
        api.loadDataWithBaseURL(BASE + path, html, "text/html", "utf-8", BASE + path);
    }

    private void js(String script, String label) {
        api.evaluateJavascript(script, value -> {
            say(label + " " + value);
            next();
        });
    }

    private void api() {
        api = page(1200);
        api.addJavascriptInterface(new Bridge(), "host");
        api.setWebChromeClient(new WebChromeClient() {
            private int last = -1;

            @Override
            public void onProgressChanged(WebView view, int progress) {
                if (last < 100 && progress == 100) {
                    say("progress " + last + " to 100");
                }
                last = progress;
            }

            @Override
            public void onReceivedTitle(WebView view, String title) {
                say("title " + title);
            }

            @Override
            public boolean onConsoleMessage(ConsoleMessage message) {
                say("console " + message.messageLevel() + " " + message.message()
                        + " line " + message.lineNumber());
                return true;
            }
        });
        api.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                say("override " + request.getUrl() + " main " + request.isForMainFrame());
                next();
                return true;
            }

            @Override
            public void onLoadResource(WebView view, String url) {
                if (url.endsWith("missing.png")) {
                    say("resource " + url);
                }
            }

            @Override
            public void onReceivedError(WebView view, WebResourceRequest request, WebResourceError error) {
                say("error " + error.getErrorCode() + " " + error.getDescription()
                        + " main " + request.isForMainFrame() + " " + request.getUrl());
            }

            @Override
            public void doUpdateVisitedHistory(WebView view, String url, boolean reload) {
                say("visited " + url + " reload " + reload);
            }

            @Override
            public void onScaleChanged(WebView view, float before, float after) {
                say("scale grew " + (after > before));
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                Runnable then = onFinished;
                onFinished = null;
                if (then != null) {
                    ui.post(then);
                }
            }
        });
        String first = "<!doctype html><title>First</title>"
                + "<meta name=viewport content='width=device-width,maximum-scale=3'>"
                + "<body style='margin:0'><script>console.log('hi', 2);\n"
                + "localStorage.setItem('k','v');setTimeout(()=>{throw new Error('boom')},0)</script>"
                + "<div style='height:3000px'><a href='/next'>apple link</a> an Apple and apples"
                + "<br><a href='/target' style='position:absolute;top:100px;left:0;width:400px;height:200px'>big link</a></div>"
                + "<img src='missing.png'></body>";
        steps.add(() -> load("first", first, this::next));
        steps.add(() -> js("[location.href,self.origin,document.baseURI].join(' ')", "document"));
        steps.add(() -> js("[host.no()?'yes':'no',typeof host.seven(),host.seven()+1,host.text('a',true),"
                + "host.join(['x','y']),typeof host.nothing(),host.title()].join(' ')", "bridge"));
        steps.add(() -> {
            say("content " + (api.getContentHeight() > 3000) + " original " + api.getOriginalUrl());
            api.setFindListener((active, count, done) -> {
                say("find " + active + " of " + count + " " + done);
                next();
            });
            api.findAllAsync("apple");
        });
        steps.add(() -> api.findNext(true));
        steps.add(() -> {
            api.clearMatches();
            say("page down " + api.pageDown(false) + " end " + api.pageDown(true)
                    + " again " + api.pageDown(false) + " top " + api.pageUp(true));
            say("zoom can " + api.canZoomIn() + " did " + api.zoomIn() + " out " + api.zoomOut());
            Message images = Message.obtain(new Handler(Looper.getMainLooper()) {
                @Override
                public void handleMessage(Message message) {
                    say("images " + message.arg1);
                    next();
                }
            });
            api.documentHasImages(images);
        });
        steps.add(() -> {
            api.onPause();
            api.pauseTimers();
            say("paused");
            api.onResume();
            api.resumeTimers();
            Bitmap picture = Bitmap.createBitmap(10, 10, Bitmap.Config.ARGB_8888);
            api.capturePicture().draw(new Canvas(picture));
            say("resumed picture " + (picture.getPixel(1, 1) == 0xFFFFFFFF));
            api.saveWebArchive(new File(getFilesDir(), "page.mht").getPath(), false, path -> {
                say("archive " + (path != null && new File(path).length() > 500));
                next();
            });
        });
        steps.add(() -> {
            WebStorage.getInstance().deleteAllData();
            js("localStorage.getItem('k')", "storage");
        });
        steps.add(() -> js("document.querySelector('a').click()", "click"));
        steps.add(() -> load("second", "<title>Second</title>two", this::next));
        steps.add(() -> load("third", "<title>Third</title>three", this::next));
        steps.add(() -> {
            say("history " + describe(api.copyBackForwardList()) + " back2 " + api.canGoBackOrForward(-2)
                    + " back3 " + api.canGoBackOrForward(-3));
            Bundle state = new Bundle();
            say("saved " + describe(api.saveState(state)));
            onFinished = () -> {
                say("jumped to " + api.getTitle() + " " + describe(api.copyBackForwardList()));
                restore(state);
            };
            api.goBackOrForward(-2);
        });
        next();
    }

    private void restore(Bundle state) {
        root.removeView(api);
        api.destroy();
        WebView old = api;
        api = page(1200);
        api.setWebViewClient(new WebViewClient() {
            private int loads;

            @Override
            public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
                String page = request.getUrl().getLastPathSegment();
                return new WebResourceResponse("text/html", "utf-8", new ByteArrayInputStream(
                        ("<title>Again " + page + "</title>").getBytes(StandardCharsets.UTF_8)));
            }

            @Override
            public void onPageFinished(WebView view, String url) {
                loads++;
                say("restored " + loads + " " + view.getTitle() + " " + describe(view.copyBackForwardList()));
                if (loads == 1) {
                    view.goBack();
                } else if (loads == 2) {
                    view.clearHistory();
                    say("cleared " + describe(view.copyBackForwardList()) + " " + view.canGoBack());
                    steps.clear();
                    next();
                }
            }
        });
        say("restore " + describe(api.restoreState(state)) + " new view " + (old != api));
    }

    private static String describe(WebBackForwardList list) {
        return list == null ? "none" : list.getCurrentIndex() + "/" + list.getSize();
    }
}
