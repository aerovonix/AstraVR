package dev.astravr.host;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.media.AudioFormat;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.speech.RecognitionListener;
import android.speech.RecognizerIntent;
import android.speech.SpeechRecognizer;
import android.util.Log;

import java.io.IOException;
import java.util.ArrayList;
import java.util.concurrent.ConcurrentLinkedQueue;

/**
 * Voice typing for the VR keyboard: Android's speech recognizer, fed with the headset's
 * microphone instead of the tablet's (RecognizerIntent.EXTRA_AUDIO_SOURCE, Android 13+).
 *
 * {@link #start} returns the write end of a pipe; AstraVR writes 16 kHz mono PCM into it as
 * the headset's mic audio arrives, and closes it to end the utterance. Results come back
 * through {@link #poll} as "partial\ttext", "final\ttext", "error\tcode" or "end".
 */
public final class Voice implements RecognitionListener {
    private static final String TAG = "AstraVR";
    public static final int RATE = 16000;

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final ConcurrentLinkedQueue<String> EVENTS = new ConcurrentLinkedQueue<>();
    private static SpeechRecognizer recognizer;
    private static ParcelFileDescriptor readEnd;

    public static boolean available(Context ctx) {
        return SpeechRecognizer.isRecognitionAvailable(ctx);
    }

    /** Starts listening; returns the pipe's write fd (the caller owns it), or -1. */
    public static int start(Context ctx) {
        ParcelFileDescriptor[] pipe;
        try {
            pipe = ParcelFileDescriptor.createPipe();
        } catch (IOException e) {
            Log.w(TAG, "voice: pipe: " + e);
            return -1;
        }
        final ParcelFileDescriptor read = pipe[0];
        MAIN.post(() -> {
            try {
                stopNow();
                EVENTS.clear();
                // The recognizer checks AstraVR's microphone permission even though the audio is
                // the headset's. Ask on this device's screen; the keyboard says so meanwhile.
                if (ctx.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
                    Log.i(TAG, "voice: asking for the microphone permission");
                    readEnd = read;
                    stopNow();
                    if (ctx instanceof Activity) {
                        ((Activity) ctx).requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, 1);
                    }
                    EVENTS.add("error\t" + SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS);
                    EVENTS.add("end");
                    return;
                }
                Context app = ctx.getApplicationContext();
                // On-device when the phone has it (private, and it accepts an audio source);
                // otherwise the default recognition service.
                recognizer = SpeechRecognizer.isOnDeviceRecognitionAvailable(app)
                        ? SpeechRecognizer.createOnDeviceSpeechRecognizer(app)
                        : SpeechRecognizer.createSpeechRecognizer(app);
                recognizer.setRecognitionListener(new Voice());
                Intent i = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
                i.putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM);
                i.putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true);
                i.putExtra(RecognizerIntent.EXTRA_CALLING_PACKAGE, app.getPackageName());
                i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE, read);
                i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_CHANNEL_COUNT, 1);
                i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_ENCODING, AudioFormat.ENCODING_PCM_16BIT);
                i.putExtra(RecognizerIntent.EXTRA_AUDIO_SOURCE_SAMPLING_RATE, RATE);
                readEnd = read;
                recognizer.startListening(i);
                Log.i(TAG, "voice: listening");
            } catch (RuntimeException e) {
                Log.w(TAG, "voice: " + e);
                EVENTS.add("error\t-1");
            }
        });
        return pipe[1].detachFd();
    }

    /** Ends the utterance: the recognizer finishes with what it heard. */
    public static void stop() {
        MAIN.post(() -> {
            if (recognizer != null) {
                recognizer.stopListening();
            }
        });
    }

    /** Drops the utterance. */
    public static void cancel() {
        MAIN.post(Voice::stopNow);
    }

    public static String poll() {
        return EVENTS.poll();
    }

    private static void stopNow() {
        if (recognizer != null) {
            recognizer.cancel();
            recognizer.destroy();
            recognizer = null;
        }
        if (readEnd != null) {
            try {
                readEnd.close();
            } catch (IOException ignored) {
            }
            readEnd = null;
        }
    }

    private static String best(Bundle b) {
        ArrayList<String> r = b == null ? null : b.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION);
        return r == null || r.isEmpty() ? "" : r.get(0);
    }

    @Override public void onReadyForSpeech(Bundle params) { Log.i(TAG, "voice: recognizer ready"); EVENTS.add("ready"); }
    @Override public void onBeginningOfSpeech() { Log.i(TAG, "voice: speech heard"); }
    @Override public void onRmsChanged(float rmsdB) { }
    @Override public void onBufferReceived(byte[] buffer) { }
    // With an audio source of ours the recognizer holds its final result until that audio
    // ends: AstraVR closes it when told the speaker stopped.
    @Override public void onEndOfSpeech() { Log.i(TAG, "voice: speech ended"); EVENTS.add("speechend"); }
    @Override public void onEvent(int eventType, Bundle params) { }

    @Override
    public void onError(int error) {
        Log.i(TAG, "voice: error " + error);
        EVENTS.add("error\t" + error);
        EVENTS.add("end");
        MAIN.post(Voice::stopNow);
    }

    @Override
    public void onPartialResults(Bundle partial) {
        EVENTS.add("partial\t" + best(partial));
    }

    @Override
    public void onResults(Bundle results) {
        String text = best(results);
        Log.i(TAG, "voice: result, " + text.length() + " chars");
        EVENTS.add("final\t" + text);
        EVENTS.add("end");
        MAIN.post(Voice::stopNow);
    }
}
