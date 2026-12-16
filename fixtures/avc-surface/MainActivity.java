package org.pengudroid.avcsurface;

import android.app.Activity;
import android.media.MediaCodec;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Bundle;
import android.os.SystemClock;
import android.util.Log;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import java.io.DataInputStream;
import java.nio.ByteBuffer;

public final class MainActivity extends Activity implements SurfaceHolder.Callback {
    private static final String TAG = "AvcSurface";
    private boolean started;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        SurfaceView view = new SurfaceView(this);
        view.getHolder().addCallback(this);
        setContentView(view);
    }

    @Override public void surfaceCreated(SurfaceHolder holder) {
        if (started) return;
        started = true;
        new Thread(() -> {
            try {
                Thread.sleep(800);
                play(holder.getSurface());
                Log.i(TAG, "PASS");
            } catch (Throwable ex) {
                Log.e(TAG, "FAIL", ex);
            }
        }, "avc-test").start();
    }

    private static byte[] readBlock(DataInputStream data) throws Exception {
        byte[] bytes = new byte[data.readInt()];
        data.readFully(bytes);
        return bytes;
    }

    private void play(Surface surface) throws Exception {
        try (DataInputStream data = new DataInputStream(getAssets().open("avc.bin"))) {
            int width = data.readInt(), height = data.readInt(), count = data.readInt();
            MediaFormat format = MediaFormat.createVideoFormat("video/avc", width, height);
            MediaCodecList list = new MediaCodecList(MediaCodecList.REGULAR_CODECS);
            String name = list.findDecoderForFormat(format);
            String audio = list.findDecoderForFormat(
                    MediaFormat.createAudioFormat("audio/mp4a-latm", 48000, 2));
            Log.i(TAG, "video=" + name + " audio=" + audio);
            if (name == null) throw new IllegalStateException("no AVC decoder");
            format.setByteBuffer("csd-0", ByteBuffer.wrap(readBlock(data)));
            format.setByteBuffer("csd-1", ByteBuffer.wrap(readBlock(data)));
            MediaCodec codec = MediaCodec.createByCodecName(name);
            try {
                codec.configure(format, surface, null, 0);
                codec.start();
                MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
                long deadline = SystemClock.elapsedRealtime() + 18000;
                int sent = 0, shown = 0;
                boolean eos = false;
                while (!eos && SystemClock.elapsedRealtime() < deadline) {
                    int in = sent <= count ? codec.dequeueInputBuffer(5000) : -1;
                    if (in >= 0) {
                        byte[] packet = sent < count ? readBlock(data) : new byte[0];
                        codec.getInputBuffer(in).put(packet);
                        codec.queueInputBuffer(in, 0, packet.length, sent * 1000000L / 30,
                                sent == count ? MediaCodec.BUFFER_FLAG_END_OF_STREAM : 0);
                        sent++;
                    }
                    int out = codec.dequeueOutputBuffer(info, 10000);
                    if (out >= 0) {
                        eos = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                        boolean render = info.size > 0;
                        codec.releaseOutputBuffer(out, render);
                        if (render) {
                            if (info.presentationTimeUs != shown * 1000000L / 30)
                                throw new IllegalStateException("bad pts: " + info.presentationTimeUs);
                            shown++;
                            Thread.sleep(65);
                        }
                    }
                }
                Log.i(TAG, "sent=" + sent + " rendered=" + shown + " eos=" + eos);
                if (!eos || shown != count) throw new IllegalStateException("incomplete playback");
                codec.stop();
            } finally {
                codec.release();
            }
        }
    }

    @Override public void surfaceChanged(SurfaceHolder h, int f, int w, int height) {}
    @Override public void surfaceDestroyed(SurfaceHolder h) {}
}
