package dev.acos.fixtures.textinput;

public class ResizeAutoActivity extends ImeProbeActivity {
    @Override
    String phaseName() {
        return "resize_auto";
    }

    @Override
    boolean wantsEditor() {
        return true;
    }

    @Override
    Class<?> nextActivity() {
        return null;
    }

    @Override
    boolean opensDialogOnNext() {
        return true;
    }
}
