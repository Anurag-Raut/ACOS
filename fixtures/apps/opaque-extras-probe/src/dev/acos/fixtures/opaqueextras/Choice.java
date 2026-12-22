package dev.acos.fixtures.opaqueextras;

import android.os.Parcel;
import android.os.Parcelable;

/** An enum that is a Parcelable, the shape Kotlin's {@code @Parcelize enum class} compiles to. */
public enum Choice implements Parcelable {
    FIRST,
    SECOND;

    public static final Parcelable.Creator<Choice> CREATOR = new Parcelable.Creator<Choice>() {
        @Override
        public Choice createFromParcel(Parcel source) {
            return valueOf(source.readString());
        }

        @Override
        public Choice[] newArray(int size) {
            return new Choice[size];
        }
    };

    @Override
    public int describeContents() {
        return 0;
    }

    @Override
    public void writeToParcel(Parcel dest, int flags) {
        dest.writeString(name());
    }
}
