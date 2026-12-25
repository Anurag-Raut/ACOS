package dev.acos.fixtures.textinput;

public class ResizeActivity extends SoftInputActivity {
    @Override
    String probeName() {
        return "resize";
    }

    @Override
    Class<?> nextActivity() {
        return PanActivity.class;
    }
}
