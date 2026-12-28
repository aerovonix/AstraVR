package dev.astravr.host;

import android.content.Context;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.view.textservice.SentenceSuggestionsInfo;
import android.view.textservice.SpellCheckerSession;
import android.view.textservice.SuggestionsInfo;
import android.view.textservice.TextInfo;
import android.view.textservice.TextServicesManager;

import java.util.Locale;

/**
 * Spelling suggestions for the VR keyboard, from the system spell checker (whatever the user
 * picked in Android's settings, e.g. Gboard's). Asynchronous: {@link #check} asks about a
 * word, {@link #poll} hands back the newest answer.
 */
public final class Spell implements SpellCheckerSession.SpellCheckerSessionListener {
    private static final String TAG = "AstraVR";
    private static final int ATTRS = SuggestionsInfo.RESULT_ATTR_IN_THE_DICTIONARY
            | SuggestionsInfo.RESULT_ATTR_LOOKS_LIKE_TYPO
            | SuggestionsInfo.RESULT_ATTR_HAS_RECOMMENDED_SUGGESTIONS;

    private static Spell instance;

    private final Handler handler;
    private SpellCheckerSession session;
    private int seq;
    private String asked;
    /** "word \t flags \t suggestion \t ..." for the newest answer, until polled. */
    private volatile String answer;

    private Spell(Context ctx) {
        HandlerThread t = new HandlerThread("astravr-spell");
        t.start();
        handler = new Handler(t.getLooper());
        handler.post(() -> {
            TextServicesManager tsm = ctx.getSystemService(TextServicesManager.class);
            if (tsm == null || !tsm.isSpellCheckerEnabled()) {
                Log.i(TAG, "spell checker: none enabled");
                return;
            }
            SpellCheckerSession.SpellCheckerSessionParams p = new SpellCheckerSession.SpellCheckerSessionParams.Builder()
                    .setLocale(Locale.getDefault())
                    .setShouldReferToSpellCheckerLanguageSettings(true)
                    .setSupportedAttributes(ATTRS)
                    .build();
            session = tsm.newSpellCheckerSession(p, handler::post, this);
            Log.i(TAG, "spell checker: " + (session != null ? session.getSpellChecker().getPackageName() : "unavailable"));
        });
    }

    /** Starts the spell checker session (once). */
    public static synchronized void start(Context ctx) {
        if (instance == null) {
            instance = new Spell(ctx.getApplicationContext());
        }
    }

    /** Asks about one word; the answer comes later through {@link #poll}. */
    public static void check(String word) {
        Spell s = instance;
        if (s == null) {
            return;
        }
        s.handler.post(() -> {
            if (s.session == null) {
                return;
            }
            s.seq++;
            s.asked = word;
            s.session.getSentenceSuggestions(new TextInfo[] { new TextInfo(word, 0, word.length(), 0, s.seq) }, 5);
        });
    }

    /** The newest answer since the last poll, or null. */
    public static String poll() {
        Spell s = instance;
        if (s == null) {
            return null;
        }
        String a = s.answer;
        s.answer = null;
        return a;
    }

    @Override
    public void onGetSentenceSuggestions(SentenceSuggestionsInfo[] results) {
        // Only the answer to the newest question matters (older words have changed since).
        String word = asked;
        int flags = SuggestionsInfo.RESULT_ATTR_IN_THE_DICTIONARY;
        StringBuilder sb = new StringBuilder();
        if (results != null) {
            for (SentenceSuggestionsInfo r : results) {
                if (r == null) {
                    continue;
                }
                for (int i = 0; i < r.getSuggestionsCount(); i++) {
                    SuggestionsInfo si = r.getSuggestionsInfoAt(i);
                    if (si == null) {
                        continue;
                    }
                    if (si.getSequence() != seq) {
                        return; // an answer about an older word
                    }
                    flags = si.getSuggestionsAttributes();
                    for (int j = 0; j < si.getSuggestionsCount(); j++) {
                        sb.append('\t').append(si.getSuggestionAt(j));
                    }
                }
            }
        }
        answer = word + "\t" + flags + sb;
    }

    @Override
    public void onGetSuggestions(SuggestionsInfo[] results) {
    }
}
