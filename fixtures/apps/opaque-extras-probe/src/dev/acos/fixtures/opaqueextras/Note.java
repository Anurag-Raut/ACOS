package dev.acos.fixtures.opaqueextras;

import java.io.Serializable;

/** A Serializable extra. */
public final class Note implements Serializable {
    private static final long serialVersionUID = 1L;

    public final String text;
    public final int number;

    public Note(String text, int number) {
        this.text = text;
        this.number = number;
    }
}
