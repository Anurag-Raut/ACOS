package dev.acos.fixtures.opaqueextras;

import android.content.Intent;

/** Writes and reads the three app-defined extras. */
final class Extras {
    static final String TAG = "AcosOpaqueExtras";

    private Extras() {
    }

    static Intent put(Intent intent, String label) {
        return intent
                .putExtra("choice", (android.os.Parcelable) Choice.SECOND)
                .putExtra("args", new Args(true, label, Choice.FIRST))
                .putExtra("note", new Note(label, 42));
    }

    static String describe(Intent intent) {
        Choice choice = intent.getParcelableExtra("choice", Choice.class);
        Args args = intent.getParcelableExtra("args", Args.class);
        Note note = intent.getSerializableExtra("note", Note.class);
        return "choice=" + choice
                + " args=" + (args == null ? null : args.flag + "/" + args.label + "/" + args.choice)
                + " note=" + (note == null ? null : note.text + "/" + note.number);
    }
}
