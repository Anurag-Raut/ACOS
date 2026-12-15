package dev.acos.fixtures.textinput;

import android.content.Context;
import android.util.AttributeSet;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.widget.EditText;

public class StubbornEditText extends EditText {
    public StubbornEditText(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo outAttrs) {
        InputConnection base = super.onCreateInputConnection(outAttrs);
        if (base == null) {
            return null;
        }
        return new InputConnectionWrapper(base, false) {
            @Override
            public boolean performContextMenuAction(int id) {
                if (id == android.R.id.selectAll) {
                    return false;
                }
                return super.performContextMenuAction(id);
            }

            @Override
            public boolean commitText(CharSequence text, int newCursorPosition) {
                if (text.length() == 0) {
                    return true;
                }
                return super.commitText(text, newCursorPosition);
            }
        };
    }
}
