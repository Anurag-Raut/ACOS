package dev.acos.fixtures.textinput;

public class PanActivity extends SoftInputActivity {
    @Override
    String probeName() {
        return "pan";
    }

    @Override
    Class<?> nextActivity() {
        return ResizeActivity.class;
    }
}
