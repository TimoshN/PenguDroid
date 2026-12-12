// Standalone ART gate, not linked to MaxNext. Run against an isolated PulseAudio
// null sink. Input: check-codec2-aac.py --make's AAC-LC fixture.packets.
import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaFormat;
import android.os.Looper;
import java.io.File;
import java.lang.reflect.Method;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;

public final class Codec2AacPlaybackProbe {
    private static Context standaloneContext() throws Exception {
        if (Looper.getMainLooper() == null) Looper.prepareMainLooper();
        // Supply the framework system Context in the standalone ART process.
        // Do not bind the user's APK or substitute its Application state.
        Class<?> type = Class.forName("android.app.ActivityThread");
        Method current = type.getDeclaredMethod("currentActivityThread");
        current.setAccessible(true);
        Object thread = current.invoke(null);
        require(thread != null, "set PENGUDROID_PROBE_MAIN_THREAD=1 for the standalone ART context");
        Method get = type.getDeclaredMethod("getSystemContext");
        get.setAccessible(true);
        return (Context) get.invoke(thread);
    }

    public static void main(String[] args) throws Exception {
        String input = System.getenv("PENGUDROID_PROBE_AAC_FIXTURE");
        require(input != null, "set PENGUDROID_PROBE_AAC_FIXTURE to fixture.packets");
        File fixture = new File(input);
        require(fixture.isFile() && fixture.length() <= 262144, "invalid fixture size");
        ByteBuffer data = ByteBuffer.wrap(Files.readAllBytes(fixture.toPath()))
                .order(ByteOrder.LITTLE_ENDIAN);
        List<byte[]> units = new ArrayList<>();
        List<Long> timestamps = new ArrayList<>();
        while (data.hasRemaining()) {
            require(data.remaining() >= 12 && units.size() <= 31, "invalid fixture header");
            int size = data.getInt();
            long pts = data.getLong();
            require(size > 0 && size <= data.remaining() && pts >= 0, "invalid access unit");
            byte[] unit = new byte[size];
            data.get(unit);
            units.add(unit);
            timestamps.add(pts);
        }
        require(units.size() > 2 && units.get(0).length == 2, "expected AudioSpecificConfig");
        Context context = standaloneContext();
        MediaCodec codec = MediaCodec.createDecoderByType("audio/mp4a-latm");
        AudioTrack track = null;
        try {
            require(codec.getName().equals("c2.android.aac.decoder"), codec.getName());
            MediaFormat format = MediaFormat.createAudioFormat("audio/mp4a-latm", 48000, 2);
            format.setByteBuffer("csd-0", ByteBuffer.wrap(units.get(0)));
            codec.configure(format, null, null, 0);
            codec.start();
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            int in = 1, out = 1, bytes = 0;
            boolean eos = false;
            long end = System.nanoTime() + 15_000_000_000L;
            while (!eos && System.nanoTime() < end) {
                if (in <= units.size()) {
                    int slot = codec.dequeueInputBuffer(5000);
                    if (slot >= 0) {
                        if (in == units.size()) {
                            codec.queueInputBuffer(slot, 0, 0, timestamps.get(in - 1),
                                    MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                        } else {
                            ByteBuffer buf = codec.getInputBuffer(slot);
                            buf.put(units.get(in));
                            codec.queueInputBuffer(slot, 0, units.get(in).length, timestamps.get(in), 0);
                        }
                        in++;
                    }
                }
                int slot = codec.dequeueOutputBuffer(info, 5000);
                if (slot == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    System.out.println("AAC format " + codec.getOutputFormat());
                } else if (slot >= 0) {
                    if (info.size > 0) {
                        require(out < timestamps.size() && info.presentationTimeUs == timestamps.get(out),
                                "unexpected AAC PTS " + info.presentationTimeUs + " at #" + out);
                        if (track == null) {
                            MediaFormat pcm = codec.getOutputFormat(slot);
                            require(pcm.getInteger(MediaFormat.KEY_SAMPLE_RATE) == 48000 &&
                                    pcm.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 2 &&
                                    pcm.getInteger(MediaFormat.KEY_PCM_ENCODING, 2) == 2,
                                    "unexpected PCM format " + pcm);
                            track = makeTrack(context);
                            require(track.setVolume(1.0f) == AudioTrack.SUCCESS, "AudioTrack.setVolume");
                            track.play();
                        }
                        ByteBuffer pcm = codec.getOutputBuffer(slot);
                        require(pcm.remaining() == info.size, "unexpected direct buffer bounds");
                        int wrote = track.write(pcm, info.size, AudioTrack.WRITE_BLOCKING);
                        require(wrote == info.size, "AudioTrack.write: " + wrote + "/" + info.size);
                        bytes += wrote;
                        out++;
                    }
                    eos = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                    codec.releaseOutputBuffer(slot, false);
                }
            }
            require(eos && out == units.size() && track != null && bytes == (out - 1) * 4096,
                    "incomplete AAC playback: eos=" + eos + " out=" + out + " bytes=" + bytes);
            for (int i = 0; i < 80 && track.getPlaybackHeadPosition() != bytes / 4; i++) {
                Thread.sleep(25);
            }
            require(track.getPlaybackHeadPosition() == bytes / 4, "AudioTrack playback head stalled");
            System.out.println("AAC→MediaCodec→AudioTrack: " + (out - 1) + " blocks, " + bytes +
                    " bytes, correct PTS and EOS, playback head=" + track.getPlaybackHeadPosition());
            track.stop();
            codec.stop();
        } finally {
            if (track != null) track.release();
            codec.release();
        }
    }

    private static AudioTrack makeTrack(Context context) {
        int minimum = AudioTrack.getMinBufferSize(48000, AudioFormat.CHANNEL_OUT_STEREO,
                AudioFormat.ENCODING_PCM_16BIT);
        require(minimum > 0, "AudioTrack.getMinBufferSize: " + minimum);
        return new AudioTrack.Builder().setContext(context)
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(48000)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build())
                .setBufferSizeInBytes(minimum * 2).setTransferMode(AudioTrack.MODE_STREAM).build();
    }

    private static void require(boolean valid, String text) {
        if (!valid) throw new IllegalStateException(text);
    }
}
