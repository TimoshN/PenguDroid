// Decode a synthetic Ogg/Opus tone using the installed Android framework.
// Generate it with: ffmpeg -f lavfi -i sine=frequency=997:sample_rate=48000:duration=1 -c:a libopus fixture.ogg
import android.content.Context;
import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.media.MediaCodec;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.file.Files;
import java.util.ArrayList;
import java.util.List;

public final class Codec2OpusDecodeProbe {
    public static void main(String[] args) throws Exception {
        final String mime = "audio/opus";
        String input = System.getenv("PENGUDROID_PROBE_OPUS_FIXTURE");
        require(input != null, "set PENGUDROID_PROBE_OPUS_FIXTURE to fixture.ogg");
        MediaCodecList list = MediaCodecList.class.getConstructor(int.class).newInstance(0);
        String name = (String) MediaCodecList.class.getMethod("findDecoderForFormat", MediaFormat.class)
                .invoke(list, MediaFormat.createAudioFormat(mime, 48000, 1));
        System.out.println("Opus decoder: " + name);
        require("c2.android.opus.decoder".equals(name), "expected the HIDL Opus decoder");

        // Media3 demuxes Ogg in-app. Do not rely on the Android media.extractor
        // service for this probe; feed the decoder the same Opus access units.
        List<byte[]> packets = readFixture(new File(input));
        byte[] head = packets.get(0);
        require(head.length == 19 && head[9] == 1, "expected mono OpusHead");
        int preSkip = (head[10] & 255) | ((head[11] & 255) << 8);
        MediaFormat format = MediaFormat.createAudioFormat(mime, 48000, 1);
        format.setByteBuffer("csd-0", ByteBuffer.wrap(head));
        format.setByteBuffer("csd-1", nativeLong(preSkip * 1_000_000_000L / 48000));
        format.setByteBuffer("csd-2", nativeLong(80_000_000));
        MediaCodec codec = MediaCodec.createByCodecName(name);
        try {
            codec.configure(format, null, null, 0);
            codec.start();
            java.lang.reflect.Method getInputBuffer = MediaCodec.class.getMethod("getInputBuffer", int.class);
            java.lang.reflect.Method getOutputBuffer = MediaCodec.class.getMethod("getOutputBuffer", int.class);
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            boolean inputEnded = false, outputEnded = false;
            int next = 2, samples = 0, peak = 0;
            short[] decoded = new short[49000];
            long deadline = System.nanoTime() + 10_000_000_000L;
            while (!outputEnded && System.nanoTime() < deadline) {
                if (!inputEnded) {
                    int slot = codec.dequeueInputBuffer(5000);
                    if (slot >= 0) {
                        long pts = (next - 2) * 20_000L; // libopus default frame duration
                        inputEnded = next == packets.size();
                        if (inputEnded) {
                            codec.queueInputBuffer(slot, 0, 0, pts, MediaCodec.BUFFER_FLAG_END_OF_STREAM);
                        } else {
                            byte[] packet = packets.get(next++);
                            ((ByteBuffer) getInputBuffer.invoke(codec, slot)).put(packet);
                            codec.queueInputBuffer(slot, 0, packet.length, pts, 0);
                        }
                    }
                }
                int slot = codec.dequeueOutputBuffer(info, 5000);
                if (slot == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    MediaFormat pcm = codec.getOutputFormat();
                    require(pcm.getInteger(MediaFormat.KEY_SAMPLE_RATE) == 48000 &&
                            pcm.getInteger(MediaFormat.KEY_CHANNEL_COUNT) == 1 &&
                            (!pcm.containsKey("pcm-encoding") || pcm.getInteger("pcm-encoding") == 2),
                            "unexpected PCM format " + pcm);
                } else if (slot >= 0) {
                    if (info.size > 0) {
                        ByteBuffer pcm = ((ByteBuffer) getOutputBuffer.invoke(codec, slot)).order(ByteOrder.LITTLE_ENDIAN);
                        require(pcm.remaining() == info.size && (info.size & 1) == 0, "bad PCM bounds");
                        while (pcm.hasRemaining()) {
                            require(samples < decoded.length, "too many PCM samples");
                            short value = pcm.getShort();
                            decoded[samples++] = value;
                            peak = Math.max(peak, Math.abs((int) value));
                        }
                    }
                    outputEnded = (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0;
                    codec.releaseOutputBuffer(slot, false);
                }
            }
            require(outputEnded && samples >= 47000 && samples <= 49000 && peak > 1000,
                    "incomplete Opus decode: EOS=" + outputEnded + ", samples=" + samples + ", peak=" + peak);
            System.out.println("Ogg/Opus decoded: samples=" + samples + ", peak=" + peak);
            if ("1".equals(System.getenv("PENGUDROID_PROBE_OPUS_PLAYBACK"))) play(decoded, samples);
        } finally {
            codec.release();
        }
    }

    // Opt-in: run-aurora-audio-phone.sh provides a private null sink and
    // standalone framework context. No user APK or microphone is involved.
    private static void play(short[] pcm, int count) throws Exception {
        Class<?> type = Class.forName("android.app.ActivityThread");
        Object thread = type.getMethod("currentActivityThread").invoke(null);
        require(thread != null, "set PENGUDROID_PROBE_MAIN_THREAD=1");
        Context context = (Context) type.getMethod("getSystemContext").invoke(thread);
        AudioTrack track = new AudioTrack.Builder().setContext(context)
                .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH).build())
                .setAudioFormat(new AudioFormat.Builder().setSampleRate(48000)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_MONO).build())
                .setTransferMode(AudioTrack.MODE_STREAM).setBufferSizeInBytes(4800).build();
        try {
            track.play();
            require(track.write(pcm, 0, count, AudioTrack.WRITE_BLOCKING) == count, "short PCM write");
            for (int i = 0; i < 80 && track.getPlaybackHeadPosition() != count; i++) Thread.sleep(25);
            require(track.getPlaybackHeadPosition() == count, "stalled Opus playback");
            System.out.println("Opus→AudioTrack: mono playback head=" + count);
            track.stop();
        } finally {
            track.release();
        }
    }

    private static ByteBuffer nativeLong(long value) {
        return ByteBuffer.wrap(ByteBuffer.allocate(Long.BYTES).order(ByteOrder.nativeOrder())
                .putLong(value).array());
    }

    // Ogg lacing for a bounded, single-stream synthetic fixture.
    private static List<byte[]> readFixture(File file) throws Exception {
        require(file.isFile() && file.length() <= 65536, "invalid fixture size");
        byte[] bytes = Files.readAllBytes(file.toPath());
        List<byte[]> packets = new ArrayList<>();
        ByteArrayOutputStream packet = new ByteArrayOutputStream();
        for (int page = 0; page < bytes.length;) {
            require(bytes.length - page >= 27 && bytes[page] == 'O' && bytes[page + 1] == 'g' &&
                    bytes[page + 2] == 'g' && bytes[page + 3] == 'S', "invalid Ogg page");
            int lacing = page + 27;
            int count = bytes[lacing - 1] & 255;
            int body = lacing + count;
            require(body <= bytes.length, "truncated Ogg lacing table");
            for (int i = 0; i < count; i++) {
                int size = bytes[lacing + i] & 255;
                require(size <= bytes.length - body, "truncated Ogg packet");
                packet.write(bytes, body, size);
                body += size;
                if (size < 255) {
                    packets.add(packet.toByteArray());
                    packet.reset();
                }
            }
            page = body;
        }
        require(packet.size() == 0 && packets.size() == 53, "expected a one-second Opus fixture");
        return packets;
    }

    private static void require(boolean valid, String message) {
        if (!valid) throw new IllegalStateException(message);
    }
}
