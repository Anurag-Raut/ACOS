package dev.acos.fixtures.textinput;

public class VisibleEditorActivity extends ImeProbeActivity {
    @Override
    String phaseName() {
        return "visible_editor";
    }

    @Override
    boolean wantsEditor() {
        return true;
    }

    @Override
    Class<?> nextActivity() {
        return VisibleNoEditorActivity.class;
    }
}
