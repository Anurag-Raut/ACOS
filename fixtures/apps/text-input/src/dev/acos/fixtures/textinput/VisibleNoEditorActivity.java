package dev.acos.fixtures.textinput;

public class VisibleNoEditorActivity extends ImeProbeActivity {
    @Override
    String phaseName() {
        return "visible_no_editor";
    }

    @Override
    boolean wantsEditor() {
        return false;
    }

    @Override
    Class<?> nextActivity() {
        return ResizeAutoActivity.class;
    }
}
