package dev.acos.fixtures.opaqueextras;

import android.os.Parcel;
import android.os.Parcelable;

/** A Parcelable that holds another app-defined Parcelable. */
public final class Args implements Parcelable {
    public final boolean flag;
    public final String label;
    public final Choice choice;

    public Args(boolean flag, String label, Choice choice) {
        this.flag = flag;
        this.label = label;
        this.choice = choice;
    }

    public static final Parcelable.Creator<Args> CREATOR = new Parcelable.Creator<Args>() {
        @Override
        public Args createFromParcel(Parcel source) {
            return new Args(
                    source.readInt() != 0,
                    source.readString(),
                    source.readParcelable(Args.class.getClassLoader(), Choice.class));
        }

        @Override
        public Args[] newArray(int size) {
            return new Args[size];
        }
    };

    @Override
    public int describeContents() {
        return 0;
    }

    @Override
    public void writeToParcel(Parcel dest, int flags) {
        dest.writeInt(flag ? 1 : 0);
        dest.writeString(label);
        dest.writeParcelable(choice, flags);
    }
}
