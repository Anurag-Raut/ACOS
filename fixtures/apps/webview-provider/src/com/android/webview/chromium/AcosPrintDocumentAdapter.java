package com.android.webview.chromium;

import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.print.PrintDocumentInfo;
import android.util.Base64;
import android.util.Log;
import java.io.FileOutputStream;
import java.io.IOException;
import org.json.JSONObject;

/** Renders the current WebView document to PDF through the engine. */
@SuppressWarnings("deprecation")
final class AcosPrintDocumentAdapter extends PrintDocumentAdapter {
    private final WebViewChromiumCore mCore;
    private final String mDocumentName;
    private PrintAttributes mAttributes;

    AcosPrintDocumentAdapter(WebViewChromiumCore core, String documentName) {
        mCore = core;
        mDocumentName = documentName == null || documentName.isEmpty() ? "default" : documentName;
    }

    @Override
    public void onStart() {}

    @Override
    public void onLayout(PrintAttributes oldAttributes, PrintAttributes newAttributes,
            CancellationSignal cancellationSignal, LayoutResultCallback callback, Bundle extras) {
        mAttributes = newAttributes;
        if (cancellationSignal != null && cancellationSignal.isCanceled()) {
            callback.onLayoutCancelled();
            return;
        }
        PrintDocumentInfo info = new PrintDocumentInfo.Builder(mDocumentName)
                .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
                .setPageCount(PrintDocumentInfo.PAGE_COUNT_UNKNOWN)
                .build();
        callback.onLayoutFinished(info, oldAttributes == null || !newAttributes.equals(oldAttributes));
    }

    private static String pageRanges(PageRange[] ranges) {
        if (ranges == null || ranges.length == 0) {
            return null;
        }
        StringBuilder out = new StringBuilder();
        for (PageRange range : ranges) {
            if (range == null) {
                continue;
            }
            if (range.equals(PageRange.ALL_PAGES)
                    || (range.getStart() <= 0 && range.getEnd() >= Integer.MAX_VALUE)) {
                return null;
            }
            if (out.length() > 0) {
                out.append(',');
            }
            int start = Math.max(1, range.getStart());
            int end = range.getEnd();
            if (end <= 0) {
                end = start;
            }
            out.append(start).append('-').append(Math.max(start, end));
        }
        return out.length() == 0 ? null : out.toString();
    }

    private JSONObject options(PageRange[] ranges) {
        JSONObject options = new JSONObject();
        try {
            PrintAttributes attributes = mAttributes;
            if (attributes != null) {
                PrintAttributes.MediaSize size = attributes.getMediaSize();
                if (size != null) {
                    options.put("paperWidth", size.getWidthMils() / 1000.0);
                    options.put("paperHeight", size.getHeightMils() / 1000.0);
                }
                PrintAttributes.Margins margins = attributes.getMinMargins();
                if (margins != null) {
                    options.put("marginLeft", margins.getLeftMils() / 1000.0);
                    options.put("marginTop", margins.getTopMils() / 1000.0);
                    options.put("marginRight", margins.getRightMils() / 1000.0);
                    options.put("marginBottom", margins.getBottomMils() / 1000.0);
                }
            }
            String rangeText = pageRanges(ranges);
            if (rangeText != null) {
                options.put("pageRanges", rangeText);
            }
        } catch (Exception e) {
            Log.w(WebViewChromiumCore.TAG, "print options failed: " + e);
        }
        return options;
    }

    @Override
    public void onWrite(PageRange[] pages, ParcelFileDescriptor destination,
            CancellationSignal cancellationSignal, WriteResultCallback callback) {
        if (cancellationSignal != null && cancellationSignal.isCanceled()) {
            callback.onWriteCancelled();
            return;
        }
        try {
            String data = mCore.printToPdf(options(pages));
            byte[] pdf = Base64.decode(data, Base64.DEFAULT);
            try (FileOutputStream out = new FileOutputStream(destination.getFileDescriptor())) {
                out.write(pdf);
            }
            callback.onWriteFinished(pages == null || pages.length == 0
                    ? new PageRange[] {PageRange.ALL_PAGES} : pages);
        } catch (Exception e) {
            Log.w(WebViewChromiumCore.TAG, "printToPdf failed: " + e);
            callback.onWriteFailed(e.toString());
        }
    }

    @Override
    public void onFinish() {}
}
