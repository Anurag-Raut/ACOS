package dev.acos.fixtures.opaqueextras;

import android.content.Intent;
import android.os.Binder;
import android.os.Bundle;
import android.os.Parcelable;

import java.util.Arrays;

/** Writes and reads the extras: app-defined classes, a short, two arrays and a raw binder. */
final class Extras {
    static final String TAG = "AcosOpaqueExtras";

    private static final Binder REMOTE = new Binder();

    private Extras() {
    }

    static Intent put(Intent intent, String label) {
        Bundle remote = new Bundle();
        remote.putBinder("remote", REMOTE);
        return intent
                .putExtra("choice", (Parcelable) Choice.SECOND)
                .putExtra("args", new Args(true, label, Choice.FIRST))
                .putExtra("note", new Note(label, 42))
                .putExtra("small", (short) 7)
                .putExtra("longs", new long[] {5_000_000_000L, -1})
                .putExtra("choices", new Choice[] {Choice.FIRST, Choice.SECOND})
                .putExtras(remote);
    }

    static String describe(Intent intent) {
        Choice choice = intent.getParcelableExtra("choice", Choice.class);
        Args args = intent.getParcelableExtra("args", Args.class);
        Note note = intent.getSerializableExtra("note", Note.class);
        return "choice=" + choice
                + " args=" + (args == null ? null : args.flag + "/" + args.label + "/" + args.choice)
                + " note=" + (note == null ? null : note.text + "/" + note.number)
                + " small=" + intent.getShortExtra("small", (short) 0)
                + " longs=" + Arrays.toString(intent.getLongArrayExtra("longs"))
                + " choices=" + Arrays.toString(
                        intent.getParcelableArrayExtra("choices", Choice.class))
                + " remote=" + (intent.getExtras() != null
                        && intent.getExtras().getBinder("remote") == REMOTE);
    }
}
