package dev.acos.fixtures.webviewapi;

import android.app.Activity;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.Message;
import android.util.Log;
import android.view.KeyEvent;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.ConsoleMessage;
import android.webkit.GeolocationPermissions;
import android.webkit.HttpAuthHandler;
import android.webkit.JavascriptInterface;
import android.webkit.JsResult;
import android.webkit.PermissionRequest;
import android.webkit.SslErrorHandler;
import android.webkit.ValueCallback;
import android.webkit.WebBackForwardList;
import android.webkit.WebChromeClient;
import android.webkit.WebIconDatabase;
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
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.Arrays;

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
            case "filechooser":
                fileChooser();
                break;
            case "geolocation":
                geolocation();
                break;
            case "permissions":
                permissions();
                break;
            case "fullscreen":
                fullscreen(true);
                break;
            case "fullscreen_off":
                fullscreen(false);
                break;
            case "httpauth":
                httpAuth(false);
                break;
            case "httpauth_cancel":
                httpAuth(true);
                break;
            case "ssl":
                sslError(false);
                break;
            case "ssl_cancel":
                sslError(true);
                break;
            case "icons":
                icons(true);
                break;
            case "icons_none":
                icons(false);
                break;
            case "timers":
                timers();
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

    private void fileChooser() {
        File local = new File(getFilesDir(), "local.json");
        try (FileOutputStream out = new FileOutputStream(local)) {
            out.write("{\"ok\":true}".getBytes(StandardCharsets.UTF_8));
        } catch (Exception e) {
            say("file write failed " + e);
        }
        Uri contentUri = Uri.parse("content://" + ProbeFileProvider.AUTHORITY + "/doc");
        Uri fileUri = Uri.fromFile(local);

        WebView view = page(900);
        final int[] stage = {0};
        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onShowFileChooser(
                    WebView page,
                    ValueCallback<Uri[]> filePathCallback,
                    FileChooserParams params) {
                int step = ++stage[0];
                Intent intent = params.createIntent();
                String[] extraMimes = intent.getStringArrayExtra(Intent.EXTRA_MIME_TYPES);
                say("chooser " + step
                        + " mode=" + params.getMode()
                        + " accept=" + Arrays.toString(params.getAcceptTypes())
                        + " capture=" + params.isCaptureEnabled()
                        + " title=" + params.getTitle()
                        + " hint=" + params.getFilenameHint()
                        + " action=" + intent.getAction()
                        + " type=" + intent.getType()
                        + " extraMimes=" + (extraMimes == null ? "none" : Arrays.toString(extraMimes))
                        + " multi=" + intent.getBooleanExtra(Intent.EXTRA_ALLOW_MULTIPLE, false));
                if (step == 1) {
                    Intent okIntent = new Intent().setData(contentUri);
                    Uri[] parsedOk = FileChooserParams.parseResult(Activity.RESULT_OK, okIntent);
                    Uri[] parsedCancel = FileChooserParams.parseResult(Activity.RESULT_CANCELED, okIntent);
                    say("parse ok=" + (parsedOk == null ? 0 : parsedOk.length)
                            + " cancel=" + (parsedCancel == null ? "null" : parsedCancel.length));
                    filePathCallback.onReceiveValue(parsedOk);
                    return true;
                }
                if (step == 2) {
                    Intent multiIntent = new Intent();
                    ClipData clip = ClipData.newRawUri("f1", contentUri);
                    clip.addItem(new ClipData.Item(fileUri));
                    multiIntent.setClipData(clip);
                    Uri[] parsed = FileChooserParams.parseResult(Activity.RESULT_OK, multiIntent);
                    filePathCallback.onReceiveValue(parsed);
                    return true;
                }
                if (step == 3) {
                    filePathCallback.onReceiveValue(null);
                    return true;
                }
                return false;
            }
        });
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<button onclick='f1.click()'>Pick Single</button><br>"
                + "<button onclick='f2.click()'>Pick Multi</button><br>"
                + "<button onclick='f3.click()'>Pick Cancel</button><br>"
                + "<button onclick='f4.click()'>Pick Reject</button><br>"
                + "<input id=f1 type=file accept='text/plain,.json' capture title='Pick doc' style='display:none'>"
                + "<input id=f2 type=file multiple accept='text/plain' style='display:none'>"
                + "<input id=f3 type=file style='display:none'>"
                + "<input id=f4 type=file style='display:none'>"
                + "<div id=out>chooser ready</div>"
                + "<script>"
                + "async function show(el, tag){"
                + "  const list=[];"
                + "  for(const f of el.files){ list.push(f.name+'|'+f.type+'|'+(await f.text())); }"
                + "  out.textContent=tag+' '+list.join(';');"
                + "}"
                + "f1.addEventListener('change',()=>show(f1,'single'));"
                + "f2.addEventListener('change',()=>show(f2,'multi'));"
                + "f3.addEventListener('cancel',()=>{out.textContent='cancel '+f3.files.length;});"
                + "f3.addEventListener('change',()=>show(f3,'cancel-changed'));"
                + "f4.addEventListener('cancel',()=>{out.textContent='reject '+f4.files.length;});"
                + "f4.addEventListener('change',()=>show(f4,'reject-changed'));"
                + "</script></body>", "text/html", "utf-8", null);
    }

    private void geolocation() {
        WebView view = page(900);
        final int[] promptCount = {0};
        final int[] mode = {0};
        GeolocationPermissions perms = GeolocationPermissions.getInstance();
        perms.clearAll();
        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onGeolocationPermissionsShowPrompt(
                    String origin, GeolocationPermissions.Callback callback) {
                int n = ++promptCount[0];
                say("geo prompt " + n + " " + origin);
                if (mode[0] == 1) {
                    callback.invoke(origin, false, false);
                } else if (mode[0] == 2) {
                    callback.invoke(origin, true, true);
                    perms.getOrigins(set -> say("geo origins " + set.size() + " has=" + set.contains(origin)));
                    perms.getAllowed(origin, allowed -> say("geo allowed " + allowed));
                } else if (mode[0] == 4) {
                    ui.postDelayed(() -> view.loadDataWithBaseURL(
                            BASE + "after", "<body>left</body>", "text/html", "utf-8", null), 100);
                }
            }

            @Override
            public void onGeolocationPermissionsHidePrompt() {
                say("geo hide prompt");
            }
        });
        view.addJavascriptInterface(new Object() {
            @JavascriptInterface
            public void setMode(int nextMode) {
                ui.post(() -> {
                    mode[0] = nextMode;
                    if (nextMode == 0) {
                        view.getSettings().setGeolocationEnabled(false);
                    } else if (nextMode == 1) {
                        view.getSettings().setGeolocationEnabled(true);
                    } else if (nextMode == 3) {
                        perms.clear("https://cards.example.invalid");
                        perms.getAllowed("https://cards.example.invalid",
                                allowed -> say("geo cleared allowed=" + allowed));
                        perms.allow("https://cards.example.invalid");
                        perms.getAllowed("https://cards.example.invalid",
                                allowed -> say("geo preallowed=" + allowed));
                    } else if (nextMode == 4) {
                        perms.clear("https://cards.example.invalid");
                    }
                    say("geo mode " + nextMode);
                });
            }

            @JavascriptInterface
            public void leavePage() {
                ui.post(() -> view.loadDataWithBaseURL(
                        BASE + "after", "<body>left</body>", "text/html", "utf-8", null));
            }
        }, "geoCtl");
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<button onclick=\"geoCtl.setMode(0);ask('off')\">Geo Off</button><br>"
                + "<button onclick=\"geoCtl.setMode(1);ask('deny')\">Geo Deny</button><br>"
                + "<button onclick=\"geoCtl.setMode(2);ask('allow')\">Geo Allow</button><br>"
                + "<button onclick=\"geoCtl.setMode(3);ask('pre')\">Geo Preallow</button><br>"
                + "<button onclick=\"geoCtl.setMode(4);ask('hold')\">Geo Hide</button><br>"
                + "<div id=out>geo ready</div>"
                + "<script>"
                + "function ask(tag){"
                + "  setTimeout(()=>navigator.geolocation.getCurrentPosition("
                + "    p=>{out.textContent=tag+' ok '+p.coords.latitude.toFixed(4)+','+p.coords.longitude.toFixed(4);},"
                + "    e=>{out.textContent=tag+' err '+e.code;}"
                + "  ),150);"
                + "}"
                + "</script></body>", "text/html", "utf-8", null);
    }

    private void permissions() {
        WebView view = page(900);
        final int[] step = {0};
        final PermissionRequest[] held = {null};
        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onPermissionRequest(PermissionRequest request) {
                int n = ++step[0];
                say("perm " + n + " origin=" + request.getOrigin()
                        + " res=" + Arrays.toString(request.getResources()));
                if (n == 1) {
                    request.deny();
                } else if (n == 2) {
                    request.grant(new String[] {PermissionRequest.RESOURCE_VIDEO_CAPTURE});
                } else if (n == 3) {
                    request.grant(new String[] {PermissionRequest.RESOURCE_AUDIO_CAPTURE});
                } else if (n == 4) {
                    held[0] = request;
                    ui.postDelayed(() -> view.loadDataWithBaseURL(
                            BASE + "perm-after", "<body>perm left</body>", "text/html", "utf-8", null), 100);
                }
            }

            @Override
            public void onPermissionRequestCanceled(PermissionRequest request) {
                say("perm canceled same=" + (request == held[0]));
            }
        });
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<button onclick=\"ask('deny',{audio:true,video:true})\">Perm Deny</button><br>"
                + "<button onclick=\"ask('grant',{video:true})\">Perm Grant</button><br>"
                + "<button onclick=\"ask('partial',{audio:true,video:true})\">Perm Partial</button><br>"
                + "<button onclick=\"ask('cancel',{audio:true})\">Perm Cancel</button><br>"
                + "<div id=out>perm ready</div>"
                + "<script>"
                + "function ask(tag,c){"
                + "  navigator.mediaDevices.getUserMedia(c).then("
                + "    ()=>{out.textContent=tag+' stream';},"
                + "    e=>{out.textContent=tag+' '+e.name;}"
                + "  );"
                + "}"
                + "</script></body>", "text/html", "utf-8", null);
    }

    private void fullscreen(boolean overrideCallbacks) {
        FrameLayout customContainer = new FrameLayout(this);
        customContainer.setVisibility(View.GONE);
        root.addView(customContainer, new LinearLayout.LayoutParams(-1, 600));

        android.widget.Button exitBtn = new android.widget.Button(this);
        exitBtn.setText("App Exit Fullscreen");
        root.addView(exitBtn, new LinearLayout.LayoutParams(-1, -2));

        WebView view = page(700);
        final WebChromeClient.CustomViewCallback[] activeCb = {null};
        final View[] activeView = {null};
        exitBtn.setOnClickListener(v -> {
            if (activeCb[0] != null) {
                activeCb[0].onCustomViewHidden();
            }
        });
        if (overrideCallbacks) {
            view.setWebChromeClient(new WebChromeClient() {
                @Override
                public void onShowCustomView(View customView, CustomViewCallback callback) {
                    activeView[0] = customView;
                    activeCb[0] = callback;
                    view.setVisibility(View.GONE);
                    customContainer.removeAllViews();
                    customContainer.addView(customView, new FrameLayout.LayoutParams(-1, -1));
                    customContainer.setVisibility(View.VISIBLE);
                    say("fs show view=" + (customView != null));
                }

                @Override
                public void onHideCustomView() {
                    customContainer.removeAllViews();
                    customContainer.setVisibility(View.GONE);
                    view.setVisibility(View.VISIBLE);
                    activeView[0] = null;
                    activeCb[0] = null;
                    say("fs hide");
                }
            });
        } else {
            view.setWebChromeClient(new WebChromeClient());
        }
        view.loadDataWithBaseURL(BASE, "<!doctype html><body>"
                + "<div id=player>"
                + "<button onclick=\"player.requestFullscreen().then(()=>{out.textContent='fs entered'},e=>{out.textContent='fs rejected '+e.name})\">Enter Fullscreen</button><br>"
                + "<button onclick=\"document.exitFullscreen().then(()=>{out.textContent='fs page-exited'})\">Page Exit Fullscreen</button>"
                + "<div id=out>fs ready</div>"
                + "</div>"
                + "<script>"
                + "document.addEventListener('fullscreenchange',()=>{"
                + "  out.textContent='fs state '+(document.fullscreenElement?document.fullscreenElement.id:'none');"
                + "});"
                + "</script></body>", "text/html", "utf-8", null);
    }

    @SuppressWarnings("deprecation")
    private void httpAuth(boolean alwaysCancel) {
        WebView view = page(900);
        String visitor = "ada";
        view.setHttpAuthUsernamePassword("127.0.0.1", "Vault", visitor, visitor);
        final int[] count = {0};
        view.setWebViewClient(new WebViewClient() {
            @Override
            public void onReceivedHttpAuthRequest(
                    WebView page, HttpAuthHandler handler, String host, String realm) {
                int n = ++count[0];
                boolean useStored = handler.useHttpAuthUsernamePassword();
                say("auth " + n + " host=" + host + " realm=" + realm + " useStored=" + useStored);
                if (alwaysCancel || "Locked".equals(realm)) {
                    handler.cancel();
                    return;
                }
                if (n == 1) {
                    handler.proceed("ada", "wrong");
                    return;
                }
                String[] creds = page.getHttpAuthUsernamePassword(host, realm);
                if (creds != null && creds.length == 2) {
                    handler.proceed(creds[0], creds[1]);
                } else {
                    handler.cancel();
                }
            }

            @Override
            public void onPageFinished(WebView page, String url) {
                say("auth finished " + url);
                if (!alwaysCancel && url != null && url.endsWith("/auth-secret")) {
                    page.evaluateJavascript("document.body.innerText", text -> {
                        say("auth body " + text);
                        page.loadUrl("http://127.0.0.1:18081/auth-cancel");
                    });
                }
            }
        });
        view.loadUrl("http://127.0.0.1:18081/auth-secret");
    }

    private void sslError(boolean alwaysCancel) {
        WebView view = page(900);
        final int[] count = {0};
        view.setWebViewClient(new WebViewClient() {
            @Override
            public void onReceivedSslError(
                    WebView page, SslErrorHandler handler, SslError error) {
                int n = ++count[0];
                String cn = error.getCertificate() == null || error.getCertificate().getIssuedTo() == null
                        ? "none"
                        : error.getCertificate().getIssuedTo().getCName();
                boolean hasX509 = error.getCertificate() != null
                        && error.getCertificate().getX509Certificate() != null;
                say("ssl " + n
                        + " primary=" + error.getPrimaryError()
                        + " url=" + error.getUrl()
                        + " cn=" + cn
                        + " x509=" + hasX509);
                if (alwaysCancel || n == 1) {
                    handler.cancel();
                    if (!alwaysCancel) {
                        ui.postDelayed(() -> page.evaluateJavascript(
                                "document.body ? document.body.innerText : ''", text -> {
                                    say("ssl afterCancel " + text);
                                    page.loadUrl("https://127.0.0.1:18082/tls-ok");
                                }), 400);
                    } else {
                        ui.postDelayed(() -> page.evaluateJavascript(
                                "document.body ? document.body.innerText : ''",
                                text -> say("ssl canceledBody " + text)), 400);
                    }
                } else {
                    handler.proceed();
                }
            }

            @Override
            public void onPageFinished(WebView page, String url) {
                if (url != null && url.endsWith("/tls-ok") && !alwaysCancel) {
                    page.evaluateJavascript("document.body.innerText", text -> say("ssl body " + text));
                }
            }
        });
        view.loadUrl(alwaysCancel
                ? "https://127.0.0.1:18082/tls-ok"
                : "https://127.0.0.1:18082/tls-cancel");
    }

    @SuppressWarnings("deprecation")
    private void icons(boolean withIcon) {
        WebView view = page(900);
        if (withIcon) {
            final boolean[] opened = {false};
            final boolean[] closedIcon = {false};
            final boolean[] movedOn = {false};
            view.setWebChromeClient(new WebChromeClient() {
                @Override
                public void onReceivedIcon(WebView page, Bitmap icon) {
                    if (!opened[0]) {
                        closedIcon[0] = true;
                        return;
                    }
                    Bitmap got = page.getFavicon();
                    say("icon received w=" + (icon == null ? 0 : icon.getWidth())
                            + " h=" + (icon == null ? 0 : icon.getHeight())
                            + " getFavicon=" + (got != null && got.getWidth() == 16 && got.getHeight() == 16));
                    if (!movedOn[0]) {
                        movedOn[0] = true;
                        ui.postDelayed(() -> page.loadUrl("http://127.0.0.1:18081/no-icon"), 200);
                    }
                }

                @Override
                public void onReceivedTouchIconUrl(WebView page, String url, boolean precomposed) {
                    say((opened[0] ? "touchIcon" : "closed touchIcon")
                            + " url=" + url + " pre=" + precomposed);
                }
            });
            view.setWebViewClient(new WebViewClient() {
                @Override
                public void onPageFinished(WebView page, String url) {
                    if (url == null) {
                        return;
                    }
                    if (url.contains("/icon-page") && !opened[0]) {
                        ui.postDelayed(() -> page.evaluateJavascript(
                                "(async function(){try{var r=await fetch('/__counts',{cache:'no-store'});"
                                + "var c=await r.json();return String(c['/probe-icon.png']||0);}"
                                + "catch(e){return 'error';}})()",
                                value -> {
                                    String shown = value == null ? "null" : value;
                                    if (shown.length() >= 2 && shown.startsWith("\"")
                                            && shown.endsWith("\"")) {
                                        shown = shown.substring(1, shown.length() - 1);
                                    }
                                    say("closed icons requests=" + shown
                                            + " received=" + closedIcon[0]);
                                    opened[0] = true;
                                    WebIconDatabase.getInstance().open(
                                            new File(getFilesDir(), "icons").getPath());
                                    page.loadUrl("http://127.0.0.1:18081/icon-page?open=1");
                                }), 800);
                    } else if (url.endsWith("/no-icon")) {
                        ui.postDelayed(() -> say("plain favicon="
                                + (page.getFavicon() == null ? "null" : "present")), 300);
                    }
                }
            });
            view.loadUrl("http://127.0.0.1:18081/icon-page?closed=1");
            return;
        }
        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public void onReceivedIcon(WebView page, Bitmap icon) {
                Bitmap got = page.getFavicon();
                say("icon received w=" + (icon == null ? 0 : icon.getWidth())
                        + " h=" + (icon == null ? 0 : icon.getHeight())
                        + " getFavicon=" + (got != null && got.getWidth() == 16 && got.getHeight() == 16));
            }

            @Override
            public void onReceivedTouchIconUrl(WebView page, String url, boolean precomposed) {
                say("touchIcon url=" + url + " pre=" + precomposed);
            }
        });
        view.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView page, String url) {
                if (url != null && url.endsWith("/no-icon")) {
                    ui.postDelayed(() -> say("plain favicon=" + (page.getFavicon() == null ? "null" : "present")), 300);
                }
            }
        });
        view.loadUrl("http://127.0.0.1:18081/no-icon");
    }

    private static String timersHtml(int timeoutMs) {
        return "<!doctype html><body><div id=out>timers</div><script>"
                + "window.ready = 1; window.ticks = 0; window.one = 0;"
                + "setInterval(()=>{window.ticks++;}, 20);"
                + "setTimeout(()=>{window.one = 1;}, " + timeoutMs + ");"
                + "</script></body>";
    }

    private void timersWait(WebView web, String script, int tries,
            java.util.function.Consumer<Boolean> then) {
        web.evaluateJavascript(script, value -> {
            if ("true".equals(value)) {
                then.accept(true);
            } else if (tries <= 0) {
                then.accept(false);
            } else {
                ui.postDelayed(() -> timersWait(web, script, tries - 1, then), 50);
            }
        });
    }

    private void timers() {
        WebView view = page(700);
        final boolean[] started = {false};
        view.setWebViewClient(new WebViewClient() {
            @Override
            public void onPageFinished(WebView page, String url) {
                if (!started[0]) {
                    started[0] = true;
                    timersStart(view);
                }
            }
        });
        view.loadDataWithBaseURL(BASE + "timers", timersHtml(400), "text/html", "utf-8", null);
    }

    private void timersStart(WebView view) {
        timersWait(view, "window.ready === 1 && window.ticks > 0", 80, ready -> {
            view.evaluateJavascript("(window.__mark = window.ticks, true)", ok ->
                    ui.postDelayed(() -> view.evaluateJavascript("window.ticks > window.__mark",
                            started -> {
                                say("timers start " + "true".equals(started));
                                view.pauseTimers();
                                ui.postDelayed(() -> timersPauseHeld(view), 250);
                            }), 100));
        });
    }

    private void timersPauseHeld(WebView view) {
        view.evaluateJavascript("(window.__mark = window.ticks, true)", ok ->
                ui.postDelayed(() -> view.evaluateJavascript(
                        "window.ticks === window.__mark && window.one === 0",
                        held -> {
                            say("timers pause held " + "true".equals(held));
                            timersNewPage(view);
                        }), 180));
    }

    private void timersNewPage(WebView view) {
        view.loadDataWithBaseURL(BASE + "timers-next", timersHtml(250),
                "text/html", "utf-8", null);
        timersWait(view,
                "window.ready === 1 && window.ticks === 0 && document.getElementById('out') !== null",
                80, ready -> view.evaluateJavascript("(window.__mark = window.ticks, true)", ok ->
                        ui.postDelayed(() -> view.evaluateJavascript(
                                "window.ticks === 0 && window.one === 0",
                                held -> {
                                    say("timers new page held " + "true".equals(held));
                                    timersNewView(view);
                                }), 420)));
    }

    private void timersNewView(WebView view) {
        WebView extra = page(400);
        extra.loadDataWithBaseURL(BASE + "timers-extra", timersHtml(250),
                "text/html", "utf-8", null);
        timersWait(extra, "window.ready === 1 && window.ticks === 0", 120, ready ->
                extra.evaluateJavascript("(window.__mark = window.ticks, true)", ok ->
                        ui.postDelayed(() -> extra.evaluateJavascript(
                                "window.ticks === 0 && window.one === 0",
                                held -> {
                                    say("timers new view held " + "true".equals(held));
                                    timersResume(view, extra);
                                }), 420)));
    }

    private void timersResume(WebView view, WebView extra) {
        view.resumeTimers();
        view.evaluateJavascript("(window.__mark = window.ticks, true)", ok ->
                extra.evaluateJavascript("(window.__mark = window.ticks, true)", ok2 ->
                        timersWait(view, "window.ticks > window.__mark", 80, main ->
                                timersWait(extra,
                                        "window.ticks > window.__mark && window.one === 1",
                                        80, more -> {
                                            say("timers resumed " + (main && more));
                                            say("timers done");
                                        }))));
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

    private int clickEvents;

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

    /** The next step starts after both the script result and the override call, in any order. */
    private void afterClick() {
        if (++clickEvents == 2) {
            next();
        }
    }

    private void js(String script, String label) {
        api.evaluateJavascript(script, value -> {
            say(label + " " + value);
            next();
        });
    }

    private void api() {
        api = page(1200);
        api.getSettings().setDomStorageEnabled(true);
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
                afterClick();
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
        steps.add(() -> api.evaluateJavascript("document.querySelector('a').click()", value -> {
            say("click " + value);
            afterClick();
        }));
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
