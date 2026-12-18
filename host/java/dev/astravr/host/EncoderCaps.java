package dev.astravr.host;

import android.media.MediaCodecInfo;
import android.media.MediaCodecList;

/**
 * What this device's video encoders can do, so the Stream page offers only settings they
 * can deliver: the first hardware encoder listed for each type, which is the one
 * AMediaCodec_createEncoderByType picks when there is one.
 */
public final class EncoderCaps {
    private EncoderCaps() {}

    private static MediaCodecInfo.VideoCapabilities video(String mime) {
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (!info.isEncoder()) continue;
            // A software encoder can't keep up with a VR stream: treat it as missing.
            if (!info.isHardwareAccelerated()) continue;
            for (String t : info.getSupportedTypes()) {
                if (t.equalsIgnoreCase(mime)) {
                    return info.getCapabilitiesForType(t).getVideoCapabilities();
                }
            }
        }
        return null;
    }

    /** The encoder's top bitrate in bits per second, or 0 if there is no encoder for `mime`. */
    public static int maxBitrate(String mime) {
        MediaCodecInfo.VideoCapabilities v = video(mime);
        return v == null ? 0 : v.getBitrateRange().getUpper();
    }

    /**
     * The largest multiple of 0.05 from 0.5 to 2.0 at which both eyes, each eyeW x eyeH times
     * that scale (rounded down to 32 pixels, as ALVR does), fit side by side in one frame the encoder can
     * deliver at `fps`. 0 if not even 0.5 fits (or there is no encoder).
     */
    public static float maxScale(String mime, int eyeW, int eyeH, float fps) {
        MediaCodecInfo.VideoCapabilities v = video(mime);
        if (v == null) return 0f;
        for (int step = 40; step >= 10; step--) {
            float s = step * 0.05f;
            int w = 2 * align(eyeW * s);
            int h = align(eyeH * s);
            if (v.areSizeAndRateSupported(w, h, fps)) return s;
        }
        return 0f;
    }

    private static int align(float v) {
        return (int) Math.floor(v / 32f) * 32;
    }
}
