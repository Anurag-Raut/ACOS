package dev.acos.fixtures.mediaprojectionprobe;

import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaExtractor;
import android.media.MediaFormat;
import android.media.MediaMetadataRetriever;
import android.util.Log;

import java.io.File;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.Locale;

final class MpCheck {
    private MpCheck() {
    }

    static int rgb(int r, int g, int b) {
        return ((clamp(r) << 16) | (clamp(g) << 8) | clamp(b)) & 0xffffff;
    }

    private static int clamp(int v) {
        return v < 0 ? 0 : (v > 255 ? 255 : v);
    }

    private static int[] yuvToRgb(int y, int u, int v) {
        int yy = Math.max(0, y - 16);
        int uu = u - 128;
        int vv = v - 128;
        int r = (298 * yy + 409 * vv + 128) >> 8;
        int g = (298 * yy - 100 * uu - 208 * vv + 128) >> 8;
        int b = (298 * yy + 516 * uu + 128) >> 8;
        return new int[] {clamp(r), clamp(g), clamp(b)};
    }

    private static String hex(int rgb) {
        return String.format(Locale.US, "#%06x", rgb & 0xffffff);
    }

    private static int colorDistance(int a, int b) {
        int dr = ((a >> 16) & 0xff) - ((b >> 16) & 0xff);
        int dg = ((a >> 8) & 0xff) - ((b >> 8) & 0xff);
        int db = (a & 0xff) - (b & 0xff);
        return (int) Math.sqrt((double) (dr * dr + dg * dg + db * db));
    }

    static void probeVideo(String tag, File file, String label,
                           int[][] points, int[] expectedFirst, int[] expectedLast,
                           int tolerance) {
        if (!file.exists()) {
            Log.i(tag, "VIDEO label=" + label + " err=missing");
            return;
        }
        MediaMetadataRetriever mmr = new MediaMetadataRetriever();
        String mmDur = null;
        String mmW = null;
        String mmH = null;
        String mmRot = null;
        try {
            mmr.setDataSource(file.getAbsolutePath());
            mmDur = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION);
            mmW = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH);
            mmH = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT);
            mmRot = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION);
        } catch (Throwable t) {
            Log.i(tag, "VIDEO label=" + label + " mmr_err=" + t.getClass().getSimpleName());
        } finally {
            try {
                mmr.release();
            } catch (Throwable ignored) {
            }
        }
        MediaExtractor ex = null;
        MediaCodec codec = null;
        try {
            ex = new MediaExtractor();
            ex.setDataSource(file.getAbsolutePath());
            int track = -1;
            MediaFormat fmt = null;
            for (int i = 0; i < ex.getTrackCount(); i++) {
                MediaFormat f = ex.getTrackFormat(i);
                String mime = f.getString(MediaFormat.KEY_MIME);
                if (mime != null && mime.startsWith("video/")) {
                    track = i;
                    fmt = f;
                    break;
                }
            }
            if (track < 0 || fmt == null) {
                Log.i(tag, "VIDEO label=" + label + " err=no-video-track");
                return;
            }
            String mime = fmt.getString(MediaFormat.KEY_MIME);
            int width = fmt.containsKey(MediaFormat.KEY_WIDTH)
                    ? fmt.getInteger(MediaFormat.KEY_WIDTH) : 0;
            int height = fmt.containsKey(MediaFormat.KEY_HEIGHT)
                    ? fmt.getInteger(MediaFormat.KEY_HEIGHT) : 0;
            int rotation = 0;
            if (mmRot != null) {
                try {
                    rotation = Integer.parseInt(mmRot);
                } catch (Throwable ignored) {
                }
            }
            if (rotation == 0 && fmt.containsKey(MediaFormat.KEY_ROTATION)) {
                rotation = fmt.getInteger(MediaFormat.KEY_ROTATION);
            }
            ex.selectTrack(track);
            codec = MediaCodec.createDecoderByType(mime);
            codec.configure(fmt, null, null, 0);
            codec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            int fetchIn = 0;
            boolean inEos = false;
            boolean outEos = false;
            int frames = 0;
            int sampledW = width;
            int sampledH = height;
            int colorFormat = -1;
            int stride = 0;
            int sliceHeight = 0;
            int[][] samplePts = points;
            int[] firstColors = null;
            int[] lastColors = null;
            byte[] firstLuma = null;
            byte[] lastLuma = null;
            int gridW = 0;
            int gridH = 0;
            long firstPtsUs = -1;
            long lastPtsUs = -1;
            long deadline = System.nanoTime() + 20_000_000_000L;
            while (!outEos && System.nanoTime() < deadline) {
                if (!inEos) {
                    int idx = codec.dequeueInputBuffer(10_000);
                    if (idx >= 0) {
                        ByteBuffer in = codec.getInputBuffer(idx);
                        in.clear();
                        int sampleSize = ex.readSampleData(in, 0);
                        if (sampleSize < 0) {
                            codec.queueInputBuffer(idx, 0, 0, 0,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                            inEos = true;
                        } else {
                            long pts = ex.getSampleTime();
                            codec.queueInputBuffer(idx, 0, sampleSize, pts, 0);
                            ex.advance();
                            fetchIn++;
                        }
                    }
                }
                int oidx = codec.dequeueOutputBuffer(info, 10_000);
                if (oidx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    MediaFormat of = codec.getOutputFormat();
                    if (of.containsKey(MediaFormat.KEY_WIDTH)) {
                        sampledW = of.getInteger(MediaFormat.KEY_WIDTH);
                    }
                    if (of.containsKey(MediaFormat.KEY_HEIGHT)) {
                        sampledH = of.getInteger(MediaFormat.KEY_HEIGHT);
                    }
                    if (of.containsKey(MediaFormat.KEY_COLOR_FORMAT)) {
                        colorFormat = of.getInteger(MediaFormat.KEY_COLOR_FORMAT);
                    }
                    if (of.containsKey("stride")) {
                        stride = of.getInteger("stride");
                    }
                    if (of.containsKey("slice-height")) {
                        sliceHeight = of.getInteger("slice-height");
                    }
                } else if (oidx >= 0) {
                    if (info.size > 0) {
                        Image img = codec.getOutputImage(oidx);
                        ByteBuffer raw = img == null ? codec.getOutputBuffer(oidx) : null;
                        int fw = img != null ? img.getWidth() : sampledW;
                        int fh = img != null ? img.getHeight() : sampledH;
                        int fStride = stride > 0 ? stride : fw;
                        int fSlice = sliceHeight > 0 ? sliceHeight : fh;
                        if (samplePts == null) {
                            samplePts = new int[][] {
                                    {fw / 2, fh / 2},
                                    {fw / 4, fh / 4},
                                    {(fw * 3) / 4, (fh * 3) / 4},
                            };
                        }
                        if (gridW == 0) {
                            gridW = 17;
                            gridH = 17;
                            firstLuma = new byte[gridW * gridH];
                            lastLuma = new byte[gridW * gridH];
                        }
                        int[] colors = new int[samplePts.length];
                        for (int p = 0; p < samplePts.length; p++) {
                            int px = samplePts[p][0];
                            int py = samplePts[p][1];
                            int yv;
                            int uv;
                            int vv;
                            if (img != null) {
                                Image.Plane[] planes = img.getPlanes();
                                ByteBuffer yb = planes[0].getBuffer();
                                ByteBuffer ub = planes[1].getBuffer();
                                ByteBuffer vb = planes[2].getBuffer();
                                yv = yb.get(py * planes[0].getRowStride()
                                        + px * planes[0].getPixelStride()) & 0xff;
                                int cxp = px / 2;
                                int cyp = py / 2;
                                uv = ub.get(cyp * planes[1].getRowStride()
                                        + cxp * planes[1].getPixelStride()) & 0xff;
                                vv = vb.get(cyp * planes[2].getRowStride()
                                        + cxp * planes[2].getPixelStride()) & 0xff;
                            } else {
                                int base = info.offset;
                                yv = raw.get(base + py * fStride + px) & 0xff;
                                int ySize = fStride * fSlice;
                                int cxp = px / 2;
                                int cyp = py / 2;
                                if (colorFormat == 19) {
                                    int cw = fStride / 2;
                                    int chh = fSlice / 2;
                                    uv = raw.get(base + ySize + cyp * cw + cxp) & 0xff;
                                    vv = raw.get(base + ySize + cw * chh + cyp * cw + cxp) & 0xff;
                                } else {
                                    int uvIdx = base + ySize + cyp * fStride + (cxp * 2);
                                    uv = raw.get(uvIdx) & 0xff;
                                    vv = raw.get(uvIdx + 1) & 0xff;
                                }
                            }
                            int[] rgb = yuvToRgb(yv, uv, vv);
                            colors[p] = rgb(rgb[0], rgb[1], rgb[2]);
                        }
                        byte[] luma = new byte[gridW * gridH];
                        for (int gy = 0; gy < gridH; gy++) {
                            int py = (gridH == 1) ? 0 : (gy * (fh - 1)) / (gridH - 1);
                            for (int gx = 0; gx < gridW; gx++) {
                                int px = (gridW == 1) ? 0 : (gx * (fw - 1)) / (gridW - 1);
                                int yv;
                                if (img != null) {
                                    Image.Plane plane = img.getPlanes()[0];
                                    yv = plane.getBuffer().get(py * plane.getRowStride()
                                            + px * plane.getPixelStride()) & 0xff;
                                } else {
                                    yv = raw.get(info.offset + py * fStride + px) & 0xff;
                                }
                                luma[gy * gridW + gx] = (byte) yv;
                            }
                        }
                        if (frames == 0) {
                            firstColors = colors;
                            firstLuma = luma;
                            firstPtsUs = info.presentationTimeUs;
                        }
                        lastColors = colors;
                        lastLuma = luma;
                        lastPtsUs = info.presentationTimeUs;
                        frames++;
                    }
                    codec.releaseOutputBuffer(oidx, false);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                        outEos = true;
                    }
                }
            }
            int diffMax = 0;
            long diffSum = 0;
            int diffCount = 0;
            if (firstLuma != null && lastLuma != null) {
                for (int i = 0; i < firstLuma.length; i++) {
                    int d = Math.abs((firstLuma[i] & 0xff) - (lastLuma[i] & 0xff));
                    if (d > diffMax) {
                        diffMax = d;
                    }
                    diffSum += d;
                    diffCount++;
                }
            }
            double diffMean = diffCount > 0 ? (double) diffSum / diffCount : 0.0;
            boolean changed = frames > 1 && diffMax >= 1;
            boolean hasExpected = expectedFirst != null || expectedLast != null;
            boolean match = hasExpected;
            if (expectedFirst != null && firstColors != null) {
                for (int p = 0; p < expectedFirst.length && p < firstColors.length; p++) {
                    if (colorDistance(firstColors[p], expectedFirst[p]) > tolerance) {
                        match = false;
                    }
                }
            }
            if (expectedLast != null && lastColors != null) {
                for (int p = 0; p < expectedLast.length && p < lastColors.length; p++) {
                    if (colorDistance(lastColors[p], expectedLast[p]) > tolerance) {
                        match = false;
                    }
                }
            }
            StringBuilder sb = new StringBuilder();
            sb.append("VIDEO label=").append(label)
                    .append(" w=").append(sampledW)
                    .append(" h=").append(sampledH)
                    .append(" dur_ms=").append(mmDur == null ? "?" : mmDur)
                    .append(" frames=").append(frames)
                    .append(" rot=").append(rotation)
                    .append(" color=").append(colorFormat)
                    .append(" first=");
            appendColors(sb, firstColors);
            sb.append(" last=");
            appendColors(sb, lastColors);
            sb.append(" diff_max=").append(diffMax)
                    .append(" diff_mean=").append(String.format(Locale.US, "%.2f", diffMean))
                    .append(" changed=").append(changed);
            if (hasExpected) {
                sb.append(" match=").append(match);
            }
            if (mmW != null && mmH != null) {
                sb.append(" mm=").append(mmW).append("x").append(mmH);
            }
            if (firstPtsUs >= 0 && lastPtsUs >= 0) {
                sb.append(" span_ms=").append((lastPtsUs - firstPtsUs) / 1000L);
            }
            Log.i(tag, sb.toString());
        } catch (Throwable t) {
            Log.i(tag, "VIDEO label=" + label + " err=" + t.getClass().getSimpleName()
                    + ": " + t.getMessage());
        } finally {
            if (codec != null) {
                try {
                    codec.stop();
                } catch (Throwable ignored) {
                }
                try {
                    codec.release();
                } catch (Throwable ignored) {
                }
            }
            if (ex != null) {
                try {
                    ex.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }

    private static void appendColors(StringBuilder sb, int[] colors) {
        if (colors == null) {
            sb.append("none");
            return;
        }
        for (int i = 0; i < colors.length; i++) {
            if (i > 0) sb.append(',');
            sb.append(hex(colors[i]));
        }
    }

    static void probeAudio(String tag, File file, String label, double expectedHz,
                           int expectedSampleRate, int expectedChannels) {
        if (!file.exists()) {
            Log.i(tag, "AUDIO label=" + label + " err=missing");
            return;
        }
        MediaMetadataRetriever mmr = new MediaMetadataRetriever();
        String mmDur = null;
        try {
            mmr.setDataSource(file.getAbsolutePath());
            mmDur = mmr.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION);
        } catch (Throwable ignored) {
        } finally {
            try {
                mmr.release();
            } catch (Throwable ignored) {
            }
        }
        MediaExtractor ex = null;
        MediaCodec codec = null;
        try {
            ex = new MediaExtractor();
            ex.setDataSource(file.getAbsolutePath());
            int track = -1;
            MediaFormat fmt = null;
            for (int i = 0; i < ex.getTrackCount(); i++) {
                MediaFormat f = ex.getTrackFormat(i);
                String mime = f.getString(MediaFormat.KEY_MIME);
                if (mime != null && mime.startsWith("audio/")) {
                    track = i;
                    fmt = f;
                    break;
                }
            }
            if (track < 0 || fmt == null) {
                Log.i(tag, "AUDIO label=" + label + " err=no-audio-track");
                return;
            }
            String mime = fmt.getString(MediaFormat.KEY_MIME);
            int sampleRate = fmt.containsKey(MediaFormat.KEY_SAMPLE_RATE)
                    ? fmt.getInteger(MediaFormat.KEY_SAMPLE_RATE) : 0;
            int channels = fmt.containsKey(MediaFormat.KEY_CHANNEL_COUNT)
                    ? fmt.getInteger(MediaFormat.KEY_CHANNEL_COUNT) : 0;
            ex.selectTrack(track);
            codec = MediaCodec.createDecoderByType(mime);
            codec.configure(fmt, null, null, 0);
            codec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            boolean inEos = false;
            boolean outEos = false;
            int fed = 0;
            short[] pcm = new short[1 << 16];
            int pcmLen = 0;
            long deadline = System.nanoTime() + 20_000_000_000L;
            while (!outEos && System.nanoTime() < deadline) {
                if (!inEos) {
                    int idx = codec.dequeueInputBuffer(10_000);
                    if (idx >= 0) {
                        ByteBuffer in = codec.getInputBuffer(idx);
                        in.clear();
                        int sampleSize = ex.readSampleData(in, 0);
                        if (sampleSize < 0) {
                            codec.queueInputBuffer(idx, 0, 0, 0,
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                            inEos = true;
                        } else {
                            long pts = ex.getSampleTime();
                            codec.queueInputBuffer(idx, 0, sampleSize, pts, 0);
                            ex.advance();
                            fed++;
                        }
                    }
                }
                int oidx = codec.dequeueOutputBuffer(info, 10_000);
                if (oidx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    MediaFormat of = codec.getOutputFormat();
                    if (of.containsKey(MediaFormat.KEY_SAMPLE_RATE)) {
                        sampleRate = of.getInteger(MediaFormat.KEY_SAMPLE_RATE);
                    }
                    if (of.containsKey(MediaFormat.KEY_CHANNEL_COUNT)) {
                        channels = of.getInteger(MediaFormat.KEY_CHANNEL_COUNT);
                    }
                } else if (oidx >= 0) {
                    if (info.size > 0) {
                        ByteBuffer out = codec.getOutputBuffer(oidx);
                        out.order(ByteOrder.LITTLE_ENDIAN);
                        out.position(info.offset);
                        out.limit(info.offset + info.size);
                        int need = info.size / 2;
                        if (pcmLen + need > pcm.length) {
                            short[] grown = new short[Math.max(pcm.length * 2, pcmLen + need)];
                            System.arraycopy(pcm, 0, grown, 0, pcmLen);
                            pcm = grown;
                        }
                        while (out.remaining() >= 2) {
                            pcm[pcmLen++] = out.getShort();
                        }
                    }
                    codec.releaseOutputBuffer(oidx, false);
                    if ((info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) {
                        outEos = true;
                    }
                }
            }
            int ch = Math.max(1, channels);
            long frames = pcmLen / ch;
            long durMs = sampleRate > 0 ? (frames * 1000L) / sampleRate : 0;
            double rms = 0.0;
            double amp = 0.0;
            int n = (int) Math.min(frames, sampleRate > 0 ? sampleRate * 2L : frames);
            if (n > 0) {
                double sumSq = 0.0;
                double re = 0.0;
                double im = 0.0;
                double freq = expectedHz > 0 ? expectedHz : 440.0;
                double omega = 2.0 * Math.PI * freq / (sampleRate > 0 ? sampleRate : 44100);
                for (int i = 0; i < n; i++) {
                    double s = 0.0;
                    for (int c = 0; c < ch; c++) {
                        s += pcm[i * ch + c];
                    }
                    s /= ch;
                    sumSq += s * s;
                    re += s * Math.cos(omega * i);
                    im += s * Math.sin(omega * i);
                }
                rms = Math.sqrt(sumSq / n);
                amp = 2.0 * Math.sqrt(re * re + im * im) / n;
            }
            double ratio = rms > 0 ? amp / rms : 0.0;
            boolean tone = expectedHz > 0 && amp >= 1000.0 && ratio >= 0.5;
            boolean match = (sampleRate == expectedSampleRate || expectedSampleRate <= 0)
                    && (channels == expectedChannels || expectedChannels <= 0);
            Log.i(tag, String.format(Locale.US,
                    "AUDIO label=%s sr=%d ch=%d dur_ms=%d mm_dur_ms=%s frames=%d rms=%.1f "
                            + "amp%.0f=%.1f ratio=%.2f tone=%s match=%s",
                    label, sampleRate, channels, durMs, mmDur == null ? "?" : mmDur,
                    frames, rms, expectedHz, amp, ratio, tone, match));
        } catch (Throwable t) {
            Log.i(tag, "AUDIO label=" + label + " err=" + t.getClass().getSimpleName()
                    + ": " + t.getMessage());
        } finally {
            if (codec != null) {
                try {
                    codec.stop();
                } catch (Throwable ignored) {
                }
                try {
                    codec.release();
                } catch (Throwable ignored) {
                }
            }
            if (ex != null) {
                try {
                    ex.release();
                } catch (Throwable ignored) {
                }
            }
        }
    }
}
